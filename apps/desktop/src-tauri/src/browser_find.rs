//! Find on page in a browser tab (ADR-271).
//!
//! The webview's own search does the finding: `WKWebView.find` on macOS 11 and
//! later, `ICoreWebView2Find` on Windows where the installed runtime has it. It
//! sees what the person sees, frames included, and the page takes no part. An
//! older system falls back to the page's `window.find`, which a page may have
//! replaced: its answer is read as yes or no and nothing else.
//!
//! Only WebView2 counts matches. It does so after the call, so it reports them
//! as `TabEvent::Found` (`watch`), and `find` then answers nothing.

// Linux has no browser tabs; the scripts are still compiled there for the tests.
#![cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]

/// The longest text to find, in bytes.
pub const MAX_TEXT: usize = 4096;

/// Puts the selection's end at its start, so that a search that goes on from
/// the selection finds the same match again while its text grows, and nothing
/// stays marked once a search ends.
const COLLAPSE: &str = "(function(){try{var s=window.getSelection();\
     if(s&&s.rangeCount)s.collapseToStart();}catch(e){}return true;})()";

/// The page's own search, for a webview without one: any case, around the end,
/// frames included, no dialog.
fn page_search(text: &str, back: bool) -> String {
    // A JSON string is a JavaScript one.
    let text = serde_json::Value::from(text);
    format!(
        "(function(){{try{{return window.find({text},false,{back},true,false,true,false)===true;}}\
         catch(e){{return false;}}}})()"
    )
}

/// Finds `text` in the page of `tab` (see `browser::browser_find`).
#[cfg(any(target_os = "macos", windows))]
pub async fn find<R: tauri::Runtime>(
    webview: &tauri::Webview<R>,
    tab: &str,
    text: String,
    back: bool,
    fresh: bool,
) -> Result<Option<bool>, String> {
    use crate::browser::evaluate;

    #[cfg(windows)]
    {
        use tauri::Manager;

        let (app, tab, text) = (webview.app_handle().clone(), tab.to_owned(), text.clone());
        let native = on_page(webview, move |platform, answer| {
            let started = if text.is_empty() {
                windows_find::stop(&platform)
            } else if fresh {
                windows_find::start(app, &platform, tab, &text)
            } else {
                windows_find::step(&platform, back)
            };
            let _ = answer.send(started.is_ok());
        });
        if native.await? {
            return Ok(None);
        }
    }
    #[cfg(target_os = "macos")]
    let _ = tab;
    if fresh || text.is_empty() {
        // A page too busy to answer is searched from its selection's end.
        let _ = evaluate(webview, COLLAPSE.to_owned()).await;
    }
    if text.is_empty() {
        return Ok(None);
    }
    #[cfg(target_os = "macos")]
    if crate::browser::macos_major() >= 11 {
        return on_page(webview, move |platform, answer| {
            macos_find::find(&platform, &text, back, answer);
        })
        .await
        .map(Some);
    }
    let found = evaluate(webview, page_search(&text, back)).await?;
    Ok(Some(found == "true"))
}

/// Runs `start` with the tab's platform webview on the main thread, and waits
/// for the answer it sends.
#[cfg(any(target_os = "macos", windows))]
async fn on_page<R: tauri::Runtime>(
    webview: &tauri::Webview<R>,
    start: impl FnOnce(tauri::webview::PlatformWebview, tokio::sync::oneshot::Sender<bool>)
    + Send
    + 'static,
) -> Result<bool, String> {
    let (send, answer) = tokio::sync::oneshot::channel();
    webview
        .with_webview(move |platform| start(platform, send))
        .map_err(|error| error.to_string())?;
    match tokio::time::timeout(std::time::Duration::from_secs(5), answer).await {
        Ok(Ok(found)) => Ok(found),
        Ok(Err(_)) => Err("the search was dropped".into()),
        Err(_) => Err("the page did not answer in time".into()),
    }
}

/// Reports a search's matches in `tab` from now on.
#[cfg(windows)]
pub fn watch<R: tauri::Runtime>(app: &tauri::AppHandle<R>, webview: &tauri::Webview<R>, tab: &str) {
    let (app, tab) = (app.clone(), tab.to_owned());
    // An older runtime has no search of its own to report on.
    let _ = webview.with_webview(move |platform| {
        let _ = windows_find::watch(&app, &platform, &tab);
    });
}

#[cfg(target_os = "macos")]
mod macos_find {
    use std::cell::Cell;
    use std::ptr::NonNull;

    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2_foundation::NSString;
    use objc2_web_kit::{WKFindConfiguration, WKFindResult, WKWebView};
    use tokio::sync::oneshot::Sender;

    /// Runs on the main thread (`with_webview`), on macOS 11 or later.
    pub fn find(
        platform: &tauri::webview::PlatformWebview,
        text: &str,
        back: bool,
        answer: Sender<bool>,
    ) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        // SAFETY: Tauri hands out the tab's live WKWebView on the main thread,
        // which owns it.
        let view: &WKWebView = unsafe { &*platform.inner().cast::<WKWebView>() };
        let answer = Cell::new(Some(answer));
        let done = RcBlock::new(move |result: NonNull<WKFindResult>| {
            if let Some(answer) = answer.take() {
                // SAFETY: WebKit passes a live result.
                let _ = answer.send(unsafe { result.as_ref().matchFound() });
            }
        });
        // SAFETY: plain setters and a search, all on the main thread; WebKit
        // copies the block and calls it once.
        unsafe {
            let how = WKFindConfiguration::new(mtm);
            how.setBackwards(back);
            how.setCaseSensitive(false);
            how.setWraps(true);
            view.findString_withConfiguration_completionHandler(
                &NSString::from_str(text),
                Some(&how),
                &done,
            );
        }
    }
}

#[cfg(windows)]
mod windows_find {
    use tauri::webview::PlatformWebview;
    use tauri::{AppHandle, Runtime};
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_28, ICoreWebView2Environment15, ICoreWebView2Find,
    };
    use webview2_com::{
        FindActiveMatchIndexChangedEventHandler, FindMatchCountChangedEventHandler,
        FindStartCompletedHandler,
    };
    use windows::core::{HSTRING, Interface, Result};

    use crate::browser::{TabEvent, emit};

    /// The tab's search; an error where the runtime has none.
    fn search(platform: &PlatformWebview) -> Result<ICoreWebView2Find> {
        // SAFETY: COM calls on the tab's live controller, on the main thread
        // `with_webview` runs this on.
        unsafe {
            platform
                .controller()
                .CoreWebView2()?
                .cast::<ICoreWebView2_28>()?
                .Find()
        }
    }

    fn report<R: Runtime>(app: &AppHandle<R>, tab: &str, search: &ICoreWebView2Find) -> Result<()> {
        let (mut current, mut total) = (0, 0);
        // SAFETY: COM reads into locals, on the thread that owns the search.
        unsafe {
            search.ActiveMatchIndex(&mut current)?;
            search.MatchCount(&mut total)?;
        }
        emit(
            app,
            TabEvent::Found {
                tab: tab.to_owned(),
                // -1 while no match is shown; the first is 1.
                current: u32::try_from(current).ok().filter(|current| *current > 0),
                total: u32::try_from(total).unwrap_or_default(),
            },
        );
        Ok(())
    }

    /// Runs on the main thread (`with_webview`), where WebView2 calls back.
    pub fn watch<R: Runtime>(
        app: &AppHandle<R>,
        platform: &PlatformWebview,
        tab: &str,
    ) -> Result<()> {
        let search = search(platform)?;
        let (count_app, count_tab) = (app.clone(), tab.to_owned());
        let counted = FindMatchCountChangedEventHandler::create(Box::new(move |search, _| {
            search.map_or(Ok(()), |search| report(&count_app, &count_tab, &search))
        }));
        let (index_app, index_tab) = (app.clone(), tab.to_owned());
        let moved = FindActiveMatchIndexChangedEventHandler::create(Box::new(move |search, _| {
            search.map_or(Ok(()), |search| report(&index_app, &index_tab, &search))
        }));
        let mut token = 0;
        // SAFETY: the tab's live search, on its own thread. The handlers live
        // as long as it does.
        unsafe {
            search.add_MatchCountChanged(&counted, &mut token)?;
            search.add_ActiveMatchIndexChanged(&moved, &mut token)
        }
    }

    /// Starts a search from the top of the page. An error means the runtime
    /// cannot search, and nothing was started.
    pub fn start<R: Runtime>(
        app: AppHandle<R>,
        platform: &PlatformWebview,
        tab: String,
        text: &str,
    ) -> Result<()> {
        let search = search(platform)?;
        let started = search.clone();
        // No match at all changes no count, so the start reports as well.
        let done =
            FindStartCompletedHandler::create(Box::new(move |_| report(&app, &tab, &started)));
        // SAFETY: as in `search`.
        unsafe {
            let options = platform
                .environment()
                .cast::<ICoreWebView2Environment15>()?
                .CreateFindOptions()?;
            options.SetFindTerm(&HSTRING::from(text))?;
            options.SetIsCaseSensitive(false)?;
            options.SetShouldHighlightAllMatches(true)?;
            // rein draws the bar.
            options.SetSuppressDefaultFindDialog(true)?;
            // Without it, the same text again would go on from the last match.
            search.Stop()?;
            search.Start(&options, &done)
        }
    }

    pub fn step(platform: &PlatformWebview, back: bool) -> Result<()> {
        let search = search(platform)?;
        // SAFETY: as in `search`.
        unsafe {
            if back {
                search.FindPrevious()
            } else {
                search.FindNext()
            }
        }
    }

    pub fn stop(platform: &PlatformWebview) -> Result<()> {
        // SAFETY: as in `search`.
        unsafe { search(platform)?.Stop() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pages_own_search_gets_the_text_as_a_string_and_nothing_more() {
        let script = page_search("a\"),alert(1)//\\\n\u{2028}</script>", true);
        assert!(
            script.contains(r#"window.find("a\"),alert(1)//\\\n"#),
            "{script}"
        );
        assert!(script.contains("\",false,true,true,false,true,false)===true"));
        assert!(page_search("x", false).contains(r#"window.find("x",false,false,true,"#));
        assert!(!script.contains('\n') && !COLLAPSE.contains('\n'));
    }
}
