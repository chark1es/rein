//! A PNG of what a browser tab shows (ADR-148), from the platform's own
//! webview: `WKWebView.takeSnapshot` on macOS and `CapturePreview` on
//! Windows. Both render the page itself, so the picture is right even while
//! a dialog of rein's covers the panel. Linux has no browser tabs.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::Runtime;
use tokio::sync::oneshot;

/// How long a capture may take.
const CAPTURE_WAIT: Duration = Duration::from_secs(10);

type Done = Arc<Mutex<Option<oneshot::Sender<Result<Vec<u8>, String>>>>>;

fn finish(done: &Done, result: Result<Vec<u8>, String>) {
    if let Some(send) = done.lock().unwrap_or_else(|p| p.into_inner()).take() {
        let _ = send.send(result);
    }
}

/// Captures `webview` as PNG bytes.
pub async fn capture<R: Runtime>(webview: &tauri::Webview<R>) -> Result<Vec<u8>, String> {
    let (send, answer) = oneshot::channel();
    let done: Done = Arc::new(Mutex::new(Some(send)));
    let start = done.clone();
    webview
        .with_webview(move |platform| start_capture(platform, start))
        .map_err(|error| error.to_string())?;
    match tokio::time::timeout(CAPTURE_WAIT, answer).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("the capture was dropped".into()),
        Err(_) => Err("the page did not draw in time".into()),
    }
}

#[cfg(target_os = "macos")]
fn start_capture(platform: tauri::webview::PlatformWebview, done: Done) {
    use block2::RcBlock;
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImage};
    use objc2_foundation::{NSDictionary, NSError};
    use objc2_web_kit::WKWebView;

    // SAFETY: Tauri hands out the tab's live WKWebView; `with_webview` runs
    // this on the main thread, which owns it.
    let view: &WKWebView = unsafe { &*platform.inner().cast::<WKWebView>() };
    let answer = done.clone();
    let block = RcBlock::new(move |image: *mut NSImage, _error: *mut NSError| {
        // SAFETY: WebKit passes a valid image or null.
        let result = match unsafe { image.as_ref() } {
            None => Err("the page could not be captured".to_owned()),
            Some(image) => image
                .TIFFRepresentation()
                .and_then(|tiff| NSBitmapImageRep::imageRepWithData(&tiff))
                .and_then(|rep| {
                    // SAFETY: an empty dictionary is a valid property list.
                    unsafe {
                        rep.representationUsingType_properties(
                            NSBitmapImageFileType::PNG,
                            &NSDictionary::new(),
                        )
                    }
                })
                .map(|png| png.to_vec())
                .ok_or_else(|| "the capture could not be encoded".to_owned()),
        };
        finish(&answer, result);
    });
    // SAFETY: no configuration captures the visible page; the block lives
    // until WebKit has called it.
    unsafe { view.takeSnapshotWithConfiguration_completionHandler(None, &block) };
}

#[cfg(windows)]
fn start_capture(platform: tauri::webview::PlatformWebview, done: Done) {
    use webview2_com::CapturePreviewCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG;
    use windows::Win32::System::Com::StructuredStorage::{
        CreateStreamOnHGlobal, GetHGlobalFromStream,
    };
    use windows::Win32::System::Com::{IStream, STREAM_SEEK_CUR};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    let started = (|| -> windows::core::Result<()> {
        // SAFETY: COM calls on the tab's live controller, on the main thread
        // `with_webview` runs this on.
        unsafe {
            let core = platform.controller().CoreWebView2()?;
            let stream: IStream = CreateStreamOnHGlobal(Default::default(), true)?;
            let read = stream.clone();
            let answer = done.clone();
            let handler = CapturePreviewCompletedHandler::create(Box::new(
                move |result: windows::core::Result<()>| {
                    let bytes = result.and_then(|()| {
                        // The stream sits at the end of what was written;
                        // the memory behind it may be rounded up.
                        let mut written = 0u64;
                        read.Seek(0, STREAM_SEEK_CUR, Some(&mut written))?;
                        let memory = GetHGlobalFromStream(&read)?;
                        let size = GlobalSize(memory).min(written as usize);
                        let pointer = GlobalLock(memory);
                        if pointer.is_null() {
                            return Err(windows::core::Error::from_thread());
                        }
                        let bytes = std::slice::from_raw_parts(pointer.cast::<u8>(), size).to_vec();
                        let _ = GlobalUnlock(memory);
                        Ok(bytes)
                    });
                    finish(
                        &answer,
                        bytes.map_err(|error| format!("the page could not be captured: {error}")),
                    );
                    Ok(())
                },
            ));
            core.CapturePreview(
                COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                &stream,
                &handler,
            )
        }
    })();
    if let Err(error) = started {
        finish(
            &done,
            Err(format!("the page could not be captured: {error}")),
        );
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn start_capture(_platform: tauri::webview::PlatformWebview, done: Done) {
    finish(
        &done,
        Err("the built-in browser is not available on this system".into()),
    );
}
