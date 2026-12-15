//! Windows window capture (ADR-154).
//!
//! The window in front is `GetForegroundWindow`, unless it is minimized,
//! cloaked or rein's own (`select::foreground_window`). Its picture comes
//! from `PrintWindow` with `PW_RENDERFULLCONTENT` (which also draws GPU and
//! browser content), cropped to the DWM frame so the invisible resize
//! borders are left out. When `PrintWindow` fails the capture fails: rein
//! never copies the screen, which could show whatever is over the window.
//! Its app name is the executable's FileDescription (or its file name); its
//! title is the window's text, read before the picture is drawn. App text
//! comes from UI Automation on its own thread within `text::TEXT_BUDGET`, by
//! `reader::read_window_text`: only while the window is, beyond doubt, the
//! one drawn (the same HWND, process, full title and frame, and no other
//! window of the app with that title, checked before and after the walk),
//! classifying each element before reading it. Documents give what they
//! show (their visible ranges, never the whole buffer); password fields, and
//! elements whose classification failed or timed out, give nothing.
//! Windows asks for no permission.

use std::ffi::c_void;
use std::sync::mpsc;

use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GdiFlush, SelectObject,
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
    EnumWindows, GetForegroundWindow, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, PW_RENDERFULLCONTENT,
};

use super::image::{self, Rect};
use super::reader::{
    Failed, Identity, Lookup, Observation, OneWalk, normalize_title, same_title_count,
};
use super::select::{self, Bounds, Foreground};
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

/// The window's whole text, as it is now.
fn raw_title(hwnd: HWND) -> Option<String> {
    // SAFETY: a window handle and a buffer of the length we pass.
    unsafe {
        let length = GetWindowTextLengthW(hwnd);
        if length <= 0 {
            return None;
        }
        let mut buffer = vec![0u16; length as usize + 1];
        let copied = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
        Some(wide_to_string(&buffer[..copied.max(0) as usize]))
    }
}

fn owner_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: an out-parameter of the right size; a stale handle gives 0.
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid
}

/// The titles of the app's other visible top-level windows. `Err` when the
/// enumeration failed: that is a failed observation, never "no other
/// window" (`reader::same_title_count`).
fn other_titles(hwnd: HWND, pid: u32) -> Lookup<Vec<Lookup<String>>> {
    struct Search {
        hwnd: HWND,
        pid: u32,
        titles: Vec<Lookup<String>>,
    }
    unsafe extern "system" fn each(window: HWND, data: LPARAM) -> i32 {
        // SAFETY: `data` is the `Search` below, alive for the whole call.
        let search = unsafe { &mut *(data as *mut Search) };
        // SAFETY: plain queries of a window handle Windows just gave us.
        let visible = unsafe { IsWindowVisible(window) } != 0;
        if window != search.hwnd && visible && owner_pid(window) == search.pid {
            search.titles.push(Ok(raw_title(window)));
        }
        1
    }
    let mut search = Search {
        hwnd,
        pid,
        titles: Vec::new(),
    };
    // SAFETY: the callback reads `search` only during this call. The
    // callback never stops the enumeration, so 0 means it failed.
    let enumerated = unsafe { EnumWindows(Some(each), (&mut search as *mut Search) as LPARAM) };
    if enumerated == 0 {
        return Err(Failed);
    }
    Ok(Some(search.titles))
}

/// Who the window is now, for `reader::same_window`. None when it is gone
/// or its frame cannot be read.
fn observe(hwnd: HWND) -> Option<Observation> {
    // SAFETY: a plain query of a window handle.
    if unsafe { IsWindow(hwnd) } == 0 {
        return None;
    }
    let pid = owner_pid(hwnd);
    let (window, _) = bounds(hwnd)?;
    let title = raw_title(hwnd).and_then(|raw| normalize_title(&raw));
    let same_title = match title {
        Some(_) => same_title_count(title.as_deref(), other_titles(hwnd, pid))?,
        None => 0,
    };
    Some(Observation {
        identity: Identity {
            pid: i64::from(pid),
            window: hwnd as usize as u64,
            title,
            frame: Some(Bounds {
                x: f64::from(window.left),
                y: f64::from(window.top),
                width: f64::from(window.right - window.left),
                height: f64::from(window.bottom - window.top),
            }),
        },
        same_title,
    })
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

/// Whether DWM hides the window (a suspended UWP app, another desktop).
fn cloaked(hwnd: HWND) -> bool {
    let mut value: u32 = 0;
    // SAFETY: an out-parameter of the size we pass.
    let found = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&mut value as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    found == 0 && value != 0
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
        // A memory DC like the screen's; nothing is read from the screen.
        let memory = CreateCompatibleDC(std::ptr::null_mut());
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
        let bitmap = if memory.is_null() {
            std::ptr::null_mut()
        } else {
            CreateDIBSection(
                memory,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            )
        };
        let result = if memory.is_null() || bitmap.is_null() || bits.is_null() {
            Err("could not make a bitmap".to_owned())
        } else {
            let previous = SelectObject(memory, bitmap);
            // Only the window itself; a failed draw is a failed capture.
            let drawn = select::picture_drawn(PrintWindow(hwnd, memory, PW_RENDERFULLCONTENT) != 0);
            GdiFlush();
            let result = match drawn {
                Ok(()) => {
                    let stride = width as usize * 4;
                    let pixels =
                        std::slice::from_raw_parts(bits.cast::<u8>(), stride * height as usize);
                    image::encode_bgra(pixels, stride, (width as u32, height as u32), crop)
                }
                Err(_) => Err("PrintWindow could not draw the window".to_owned()),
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
        result
    }
}

pub fn capture(include_text: bool) -> Result<RawCapture, CaptureError> {
    // SAFETY: plain queries of the foreground window and this process.
    let (hwnd, pid) = unsafe {
        let hwnd = GetForegroundWindow();
        let pid = if hwnd.is_null() { 0 } else { owner_pid(hwnd) };
        select::foreground_window(Foreground {
            present: !hwnd.is_null(),
            minimized: !hwnd.is_null() && IsIconic(hwnd) != 0,
            cloaked: !hwnd.is_null() && cloaked(hwnd),
            pid,
            own_pid: GetCurrentProcessId(),
        })?;
        (hwnd, pid)
    };
    // Who the window is, read before it is drawn: its title names the
    // picture, and app text must come from this same window and tab.
    let title = raw_title(hwnd);
    let identity = observe(hwnd).filter(|seen| {
        seen.identity.pid == i64::from(pid)
            && seen.same_title == 0
            && seen.identity.title.is_some()
            && seen.identity.title == title.as_deref().and_then(normalize_title)
    });
    let (window, frame) = bounds(hwnd).ok_or(CaptureError::NoWindow)?;
    let png = picture(hwnd, window, frame).map_err(|error| {
        diagnostics::warn(&format!("window capture failed: {error}"));
        CaptureError::Failed
    })?;
    let app_text = match (include_text, identity) {
        (false, _) => TextOutcome::Off,
        (true, Some(seen)) => app_text(hwnd as isize, seen.identity),
        (true, None) => {
            diagnostics::info(
                "window capture: the window's title is missing or shared; no app text",
            );
            TextOutcome::Unavailable
        }
    };
    Ok(RawCapture {
        png,
        app_name: app_name(pid),
        window_title: title.as_deref().and_then(text::clean_label),
        app_text,
    })
}

/// The one app-text walk this computer runs at a time.
static UIA_WALK: OneWalk = OneWalk::new();

fn app_text(hwnd: isize, captured: Identity) -> TextOutcome {
    // One walk at a time: a slow app's walk that outlived the last wait
    // keeps this one from starting a second beside it.
    let Some(walking) = UIA_WALK.begin() else {
        diagnostics::info(
            "window capture: the last capture's app text is still being read; no app text",
        );
        return TextOutcome::Unavailable;
    };
    let (sender, receiver) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("rein-capture-uia".to_owned())
        .spawn(move || {
            let _walking = walking;
            let _ = sender.send(uia::read(hwnd, &captured));
        });
    if spawned.is_err() {
        return TextOutcome::Unavailable;
    }
    let wait = text::TEXT_BUDGET + std::time::Duration::from_millis(500);
    match receiver.recv_timeout(wait) {
        Ok(Ok(found)) if !found.text.is_empty() => TextOutcome::Included(found),
        Ok(Err(super::reader::Unread::OtherWindow)) => {
            diagnostics::info(
                "window capture: the window changed while its text was read; no app text",
            );
            TextOutcome::Unavailable
        }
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
    use windows::core::{HRESULT, Interface};

    use std::time::Instant;

    use super::super::reader::{
        self, Failed, Identity, Lookup, Observation, Uia, UiaElement, Unread,
    };
    use super::super::text::{AppText, TextCollector};

    /// Milliseconds UI Automation waits on a slow app per call.
    const CALL_TIMEOUT_MS: u32 = 400;

    /// A COM answer as a lookup: an empty success (a pattern the element
    /// does not have) is `Ok(None)`; any failure, a timeout included, is
    /// `Err`.
    fn lookup<T>(result: windows::core::Result<T>) -> Lookup<T> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.code() == HRESULT(0) => Ok(None),
            Err(_) => Err(Failed),
        }
    }

    struct Element {
        element: IUIAutomationElement,
        walker: IUIAutomationTreeWalker,
    }

    impl Element {
        fn text_pattern(&self) -> Lookup<IUIAutomationTextPattern> {
            // SAFETY: a COM call on a live interface.
            lookup(unsafe {
                self.element
                    .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
            })
        }
    }

    impl UiaElement for Element {
        fn is_password(&self) -> Lookup<bool> {
            // SAFETY: a COM call on a live interface.
            lookup(unsafe { self.element.CurrentIsPassword() })
                .map(|flag| flag.map(|f| f.as_bool()))
        }

        fn has_text_pattern(&self) -> Lookup<()> {
            self.text_pattern().map(|pattern| pattern.map(|_| ()))
        }

        fn control_type(&self) -> Lookup<i32> {
            // SAFETY: a COM call on a live interface.
            lookup(unsafe { self.element.CurrentControlType() }).map(|kind| kind.map(|k| k.0))
        }

        fn name(&self) -> Option<String> {
            // SAFETY: a COM call on a live interface.
            unsafe { self.element.CurrentName() }
                .ok()
                .map(|name| name.to_string())
        }

        fn value(&self) -> Option<String> {
            // SAFETY: COM calls on live interfaces.
            unsafe {
                let pattern = self
                    .element
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .ok()?;
                pattern.CurrentValue().ok().map(|value| value.to_string())
            }
        }

        fn visible_ranges(&self, room: usize, deadline: Instant) -> Vec<String> {
            let Ok(Some(document)) = self.text_pattern() else {
                return Vec::new();
            };
            let mut out = Vec::new();
            let room = i32::try_from(room).unwrap_or(i32::MAX);
            // SAFETY: COM calls on live interfaces; failures read nothing.
            unsafe {
                let Ok(ranges) = document.GetVisibleRanges() else {
                    return out;
                };
                for index in 0..ranges.Length().unwrap_or(0) {
                    if Instant::now() >= deadline {
                        break;
                    }
                    if let Ok(body) = ranges
                        .GetElement(index)
                        .and_then(|range| range.GetText(room))
                    {
                        out.push(body.to_string());
                    }
                }
            }
            out
        }

        fn first_child(&self) -> Option<Self> {
            // SAFETY: a COM call on live interfaces; a failure ends the list.
            let element = unsafe { self.walker.GetFirstChildElement(&self.element) }.ok()?;
            Some(Element {
                element,
                walker: self.walker.clone(),
            })
        }

        fn next_sibling(&self) -> Option<Self> {
            // SAFETY: a COM call on live interfaces; a failure ends the list.
            let element = unsafe { self.walker.GetNextSiblingElement(&self.element) }.ok()?;
            Some(Element {
                element,
                walker: self.walker.clone(),
            })
        }
    }

    /// The captured window, as `reader` checks and walks it.
    struct Captured {
        hwnd: isize,
        root: IUIAutomationElement,
        walker: IUIAutomationTreeWalker,
    }

    impl reader::Window for Captured {
        type Node = Uia<Element>;

        fn observe(&self) -> Option<Observation> {
            // The tree is this HWND's, and the HWND is still who it was.
            // SAFETY: a COM call on a live interface.
            let native = unsafe { self.root.CurrentNativeWindowHandle() }.ok()?;
            if native.0 as isize != self.hwnd {
                return None;
            }
            super::observe(self.hwnd as super::HWND)
        }

        fn root(&self) -> Option<Self::Node> {
            Some(Uia::new(Element {
                element: self.root.clone(),
                walker: self.walker.clone(),
            }))
        }
    }

    pub fn read(hwnd: isize, captured: &Identity) -> Result<AppText, Unread> {
        // SAFETY: COM is set up on this thread for the walk and torn down
        // after; every interface is dropped before CoUninitialize.
        unsafe {
            let initialized = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            let found = (|| {
                let automation: IUIAutomation =
                    CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                        .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))
                        .map_err(|_| Unread::Failed)?;
                if let Ok(timeouts) = automation.cast::<IUIAutomation2>() {
                    let _ = timeouts.SetConnectionTimeout(CALL_TIMEOUT_MS);
                    let _ = timeouts.SetTransactionTimeout(CALL_TIMEOUT_MS);
                }
                let root = automation
                    .ElementFromHandle(HWND(hwnd as *mut std::ffi::c_void))
                    .map_err(|_| Unread::Failed)?;
                let walker = automation.ControlViewWalker().map_err(|_| Unread::Failed)?;
                let window = Captured { hwnd, root, walker };
                reader::read_window_text(captured, &window, TextCollector::standard())
            })();
            if initialized {
                CoUninitialize();
            }
            found
        }
    }
}
