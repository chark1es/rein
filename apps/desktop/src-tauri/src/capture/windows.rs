//! Windows window capture (ADR-154).
//!
//! The window in front is `GetForegroundWindow`. Its picture comes from
//! `PrintWindow` with `PW_RENDERFULLCONTENT` (which also draws GPU and
//! browser content), falling back to copying it off the screen, cropped to
//! the DWM frame so the invisible resize borders are left out. Its app name
//! is the executable's FileDescription (or its file name); its title is the
//! window's text. App text comes from UI Automation on its own thread within
//! `text::TEXT_BUDGET`. Windows asks for no permission.

use std::ffi::c_void;
use std::sync::mpsc;

use windows_sys::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, ReleaseDC, SRCCOPY, SelectObject,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows_sys::Win32::Storage::Xps::PrintWindow;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, PW_RENDERFULLCONTENT,
};

use super::image::{self, Rect};
use super::text;
use super::{
    CaptureError, Permission, PermissionKind, Platform, RawCapture, ShortcutRegistrar, TextOutcome,
};
use crate::diagnostics;

pub fn platform() -> Platform {
    Platform::Windows
}

pub fn supported() -> bool {
    true
}

pub fn registrar() -> ShortcutRegistrar {
    ShortcutRegistrar::System
}

pub fn screen_recording() -> Permission {
    Permission::NotNeeded
}

pub fn accessibility() -> Permission {
    Permission::NotNeeded
}

pub fn request(_kind: PermissionKind) {}

pub fn settings_url(_kind: PermissionKind) -> Option<&'static str> {
    None
}

fn wide_to_string(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn window_title(hwnd: HWND) -> Option<String> {
    // SAFETY: a window handle and a buffer of the length we pass.
    unsafe {
        let length = GetWindowTextLengthW(hwnd);
        if length <= 0 {
            return None;
        }
        let mut buffer = vec![0u16; length as usize + 1];
        let copied = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
        text::clean_label(&wide_to_string(&buffer[..copied.max(0) as usize]))
    }
}

fn process_path(pid: u32) -> Option<String> {
    // SAFETY: the handle is closed below; the buffer length is passed in.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut buffer = vec![0u16; 1024];
        let mut length = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            buffer.as_mut_ptr(),
            &mut length,
        );
        CloseHandle(process);
        (ok != 0).then(|| wide_to_string(&buffer[..length as usize]))
    }
}

/// The executable's FileDescription ("Google Chrome"), if it has one.
fn file_description(path: &str) -> Option<String> {
    let path = wide(path);
    // SAFETY: the version block is sized by the first call; VerQueryValueW
    // returns pointers into it, read while it lives.
    unsafe {
        let size = GetFileVersionInfoSizeW(path.as_ptr(), std::ptr::null_mut());
        if size == 0 {
            return None;
        }
        let mut block = vec![0u8; size as usize];
        if GetFileVersionInfoW(path.as_ptr(), 0, size, block.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let mut translation: *mut c_void = std::ptr::null_mut();
        let mut length = 0u32;
        let query = wide("\\VarFileInfo\\Translation");
        if VerQueryValueW(
            block.as_ptr().cast(),
            query.as_ptr(),
            &mut translation,
            &mut length,
        ) == 0
            || length < 4
            || translation.is_null()
        {
            return None;
        }
        let pair = translation.cast::<u16>();
        let (language, codepage) = (*pair, *pair.add(1));
        let query = wide(&format!(
            "\\StringFileInfo\\{language:04x}{codepage:04x}\\FileDescription"
        ));
        let mut value: *mut c_void = std::ptr::null_mut();
        if VerQueryValueW(
            block.as_ptr().cast(),
            query.as_ptr(),
            &mut value,
            &mut length,
        ) == 0
            || value.is_null()
            || length == 0
        {
            return None;
        }
        let chars = std::slice::from_raw_parts(value.cast::<u16>(), length as usize);
        text::clean_label(&wide_to_string(chars))
    }
}

fn app_name(pid: u32) -> Option<String> {
    let path = process_path(pid)?;
    file_description(&path).or_else(|| {
        std::path::Path::new(&path)
            .file_stem()
            .and_then(|stem| text::clean_label(&stem.to_string_lossy()))
    })
}

fn bounds(hwnd: HWND) -> Option<(RECT, RECT)> {
    let mut window = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: plain out-parameters of the sizes we pass.
    unsafe {
        if GetWindowRect(hwnd, &mut window) == 0 {
            return None;
        }
        let mut frame = window;
        let found = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&mut frame as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        );
        if found != 0 {
            frame = window;
        }
        Some((window, frame))
    }
}

/// Draws `hwnd` into a top-down 32-bit DIB and encodes the DWM frame.
fn picture(hwnd: HWND, window: RECT, frame: RECT) -> Result<Vec<u8>, String> {
    let width = window.right - window.left;
    let height = window.bottom - window.top;
    if width <= 0 || height <= 0 || width > 16_384 || height > 16_384 {
        return Err(format!("unusable window size {width}x{height}"));
    }
    let crop = Rect {
        x: (frame.left - window.left).max(0) as u32,
        y: (frame.top - window.top).max(0) as u32,
        width: (frame.right - frame.left).max(0) as u32,
        height: (frame.bottom - frame.top).max(0) as u32,
    };
    // SAFETY: every GDI object made here is released before returning; the
    // DIB's bits are read only while it is alive and after GdiFlush.
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        if screen.is_null() {
            return Err("no screen device context".to_owned());
        }
        let memory = CreateCompatibleDC(screen);
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bitmap = CreateDIBSection(
            memory,
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        let result = if memory.is_null() || bitmap.is_null() || bits.is_null() {
            Err("could not make a bitmap".to_owned())
        } else {
            let previous = SelectObject(memory, bitmap);
            let mut drawn = PrintWindow(hwnd, memory, PW_RENDERFULLCONTENT) != 0;
            if !drawn {
                // The window is in front, so the screen shows it.
                drawn = BitBlt(
                    memory,
                    0,
                    0,
                    width,
                    height,
                    screen,
                    window.left,
                    window.top,
                    SRCCOPY,
                ) != 0;
            }
            GdiFlush();
            let result = if drawn {
                let stride = width as usize * 4;
                let pixels =
                    std::slice::from_raw_parts(bits.cast::<u8>(), stride * height as usize);
                image::encode_bgra(pixels, stride, (width as u32, height as u32), crop)
            } else {
                Err("the window could not be drawn".to_owned())
            };
            SelectObject(memory, previous);
            result
        };
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
        if !memory.is_null() {
            DeleteDC(memory);
        }
        ReleaseDC(std::ptr::null_mut(), screen);
        result
    }
}

pub fn capture(include_text: bool) -> Result<RawCapture, CaptureError> {
    // SAFETY: plain queries of the foreground window and this process.
    let (hwnd, pid) = unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() || IsIconic(hwnd) != 0 {
            return Err(CaptureError::NoWindow);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == GetCurrentProcessId() {
            return Err(CaptureError::OwnWindow);
        }
        (hwnd, pid)
    };
    let (window, frame) = bounds(hwnd).ok_or(CaptureError::NoWindow)?;
    let png = picture(hwnd, window, frame).map_err(|error| {
        diagnostics::warn(&format!("window capture failed: {error}"));
        CaptureError::Failed
    })?;
    let app_text = if include_text {
        app_text(hwnd as isize)
    } else {
        TextOutcome::Off
    };
    Ok(RawCapture {
        png,
        app_name: app_name(pid),
        window_title: window_title(hwnd),
        app_text,
    })
}

fn app_text(hwnd: isize) -> TextOutcome {
    let (sender, receiver) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("rein-capture-uia".to_owned())
        .spawn(move || {
            let _ = sender.send(uia::read(hwnd));
        });
    if spawned.is_err() {
        return TextOutcome::Unavailable;
    }
    let wait = text::TEXT_BUDGET + std::time::Duration::from_millis(500);
    match receiver.recv_timeout(wait) {
        Ok(Some(found)) if !found.text.is_empty() => TextOutcome::Included(found),
        _ => TextOutcome::Unavailable,
    }
}

mod uia {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationElement,
        IUIAutomationTextPattern, IUIAutomationTreeWalker, IUIAutomationValuePattern,
        UIA_TextPatternId, UIA_ValuePatternId,
    };
    use windows::core::Interface;

    use super::super::text::{self, AppText, TextCollector};

    /// Milliseconds UI Automation waits on a slow app per call.
    const CALL_TIMEOUT_MS: u32 = 400;

    fn walk(
        walker: &IUIAutomationTreeWalker,
        element: &IUIAutomationElement,
        depth: usize,
        collector: &mut TextCollector,
    ) {
        if !collector.visit() {
            return;
        }
        // SAFETY: COM calls on live interfaces; failures are skipped.
        unsafe {
            if let Ok(name) = element.CurrentName() {
                collector.push(&name.to_string());
            }
            if let Ok(value) =
                element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            {
                if let Ok(value) = value.CurrentValue() {
                    collector.push(&value.to_string());
                }
            }
            if let Ok(document) =
                element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
            {
                let room = i32::try_from(collector.room()).unwrap_or(i32::MAX);
                if let Ok(range) = document.DocumentRange() {
                    if let Ok(body) = range.GetText(room) {
                        collector.push(&body.to_string());
                    }
                }
            }
            if depth >= text::MAX_DEPTH || collector.done() {
                return;
            }
            let mut child = walker.GetFirstChildElement(element).ok();
            while let Some(current) = child {
                if collector.done() {
                    return;
                }
                walk(walker, &current, depth + 1, collector);
                child = walker.GetNextSiblingElement(&current).ok();
            }
        }
    }

    pub fn read(hwnd: isize) -> Option<AppText> {
        // SAFETY: COM is set up on this thread for the walk and torn down
        // after; every interface is dropped before CoUninitialize.
        unsafe {
            let initialized = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            let found = (|| {
                let automation: IUIAutomation =
                    CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                        .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))
                        .ok()?;
                if let Ok(timeouts) = automation.cast::<IUIAutomation2>() {
                    let _ = timeouts.SetConnectionTimeout(CALL_TIMEOUT_MS);
                    let _ = timeouts.SetTransactionTimeout(CALL_TIMEOUT_MS);
                }
                let root = automation
                    .ElementFromHandle(HWND(hwnd as *mut std::ffi::c_void))
                    .ok()?;
                let walker = automation.ControlViewWalker().ok()?;
                let mut collector = TextCollector::standard();
                walk(&walker, &root, 0, &mut collector);
                Some(collector.finish())
            })();
            if initialized {
                CoUninitialize();
            }
            found
        }
    }
}
