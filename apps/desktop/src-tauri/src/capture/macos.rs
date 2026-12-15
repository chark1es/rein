//! macOS window capture (ADR-154).
//!
//! The window in front is the first normal-layer (0) window in Quartz's
//! on-screen list, which is ordered front to back. Its picture comes from
//! `CGWindowListCreateImage` (needs Screen Recording), encoded to PNG with
//! ImageIO; its name and title from the same list. App text is read with the
//! Accessibility API (needs Accessibility) on its own thread, within
//! `text::TEXT_BUDGET`.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::mpsc;

use objc2_core_foundation::{
    CFArray, CFBoolean, CFData, CFDictionary, CFMutableData, CFNumber, CFRetained, CFString,
    CFType, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGImage, CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess, CGWindowImageOption,
    CGWindowListCopyWindowInfo, CGWindowListOption,
};

use super::text::{self, TextCollector};
use super::{
    CaptureError, Permission, PermissionKind, Platform, RawCapture, ShortcutRegistrar, TextOutcome,
};
use crate::diagnostics;

const SCREEN_RECORDING_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";
const ACCESSIBILITY_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
    fn AXUIElementCreateApplication(pid: i32) -> *mut c_void;
    fn AXUIElementCreateSystemWide() -> *mut c_void;
    fn AXUIElementCopyAttributeValue(
        element: *const c_void,
        attribute: *const c_void,
        value: *mut *const c_void,
    ) -> i32;
    fn AXUIElementSetMessagingTimeout(element: *const c_void, seconds: f32) -> i32;
    static kAXTrustedCheckOptionPrompt: *const c_void;
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageDestinationCreateWithData(
        data: *const c_void,
        kind: *const c_void,
        count: isize,
        options: *const c_void,
    ) -> *mut c_void;
    fn CGImageDestinationAddImage(
        destination: *mut c_void,
        image: *const c_void,
        properties: *const c_void,
    );
    fn CGImageDestinationFinalize(destination: *mut c_void) -> bool;
}

pub fn platform() -> Platform {
    Platform::Macos
}

pub fn supported() -> bool {
    true
}

pub fn registrar() -> ShortcutRegistrar {
    ShortcutRegistrar::System
}

pub fn screen_recording() -> Permission {
    if CGPreflightScreenCaptureAccess() {
        Permission::Granted
    } else {
        Permission::Denied
    }
}

pub fn accessibility() -> Permission {
    // SAFETY: no arguments; reads this process's trust.
    if unsafe { AXIsProcessTrusted() } != 0 {
        Permission::Granted
    } else {
        Permission::Denied
    }
}

/// Shows macOS's own prompt for the permission. macOS shows it once per
/// app; after that only System Settings can change the answer.
pub fn request(kind: PermissionKind) {
    match kind {
        PermissionKind::ScreenRecording => {
            let _ = CGRequestScreenCaptureAccess();
        }
        PermissionKind::Accessibility => {
            // SAFETY: the key is the framework's constant; the dictionary
            // lives across the call.
            unsafe {
                let key = &*(kAXTrustedCheckOptionPrompt as *const CFString);
                let value: &CFType = CFBoolean::new(true).as_ref();
                let options = CFDictionary::<CFString, CFType>::from_slices(&[key], &[value]);
                let raw: *const CFDictionary<CFString, CFType> = &*options;
                AXIsProcessTrustedWithOptions(raw.cast());
            }
        }
    }
}

pub fn settings_url(kind: PermissionKind) -> Option<&'static str> {
    Some(match kind {
        PermissionKind::ScreenRecording => SCREEN_RECORDING_URL,
        PermissionKind::Accessibility => ACCESSIBILITY_URL,
    })
}

/// One window from Quartz's list.
struct WindowInfo {
    id: u32,
    pid: i32,
    owner: Option<String>,
    title: Option<String>,
}

fn dictionary_value<'a>(dictionary: &'a CFDictionary, key: &str) -> Option<&'a CFType> {
    let key = CFString::from_str(key);
    let raw: *const CFString = &*key;
    // SAFETY: the dictionary holds CF objects; a missing key is null.
    let value = unsafe { dictionary.value(raw.cast()) };
    // SAFETY: a non-null value is a CF object the dictionary keeps alive.
    NonNull::new(value as *mut CFType).map(|value| unsafe { value.as_ref() })
}

fn number(dictionary: &CFDictionary, key: &str) -> Option<i64> {
    dictionary_value(dictionary, key)?
        .downcast_ref::<CFNumber>()?
        .as_i64()
}

fn string(dictionary: &CFDictionary, key: &str) -> Option<String> {
    let value = dictionary_value(dictionary, key)?.downcast_ref::<CFString>()?;
    text::clean_label(&value.to_string())
}

/// The frontmost normal window on screen.
fn front_window() -> Option<WindowInfo> {
    let list = CGWindowListCopyWindowInfo(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
    )?;
    let list: &CFArray = &list;
    for index in 0..list.count() {
        // SAFETY: Quartz's window list holds one dictionary per window.
        let entry = unsafe { list.value_at_index(index) } as *const CFDictionary;
        let Some(entry) = (unsafe { entry.as_ref() }) else {
            continue;
        };
        if number(entry, "kCGWindowLayer") != Some(0) {
            continue;
        }
        let Some(id) = number(entry, "kCGWindowNumber").and_then(|id| u32::try_from(id).ok())
        else {
            continue;
        };
        let Some(pid) = number(entry, "kCGWindowOwnerPID").and_then(|pid| i32::try_from(pid).ok())
        else {
            continue;
        };
        return Some(WindowInfo {
            id,
            pid,
            owner: string(entry, "kCGWindowOwnerName"),
            title: string(entry, "kCGWindowName"),
        });
    }
    None
}

fn image_of(window: u32) -> Option<CFRetained<CGImage>> {
    // CGRectNull: the window's own bounds.
    let null = CGRect::new(
        CGPoint::new(f64::INFINITY, f64::INFINITY),
        CGSize::new(0.0, 0.0),
    );
    #[allow(deprecated)]
    objc2_core_graphics::CGWindowListCreateImage(
        null,
        CGWindowListOption::OptionIncludingWindow,
        window,
        CGWindowImageOption::BoundsIgnoreFraming | CGWindowImageOption::BestResolution,
    )
}

fn png_of(image: &CGImage) -> Option<Vec<u8>> {
    let data = CFMutableData::new(None, 0)?;
    let kind = CFString::from_static_str("public.png");
    let data_raw: *const CFMutableData = &*data;
    let kind_raw: *const CFString = &*kind;
    let image_raw: *const CGImage = image;
    // SAFETY: every pointer is a live CF object for the duration; the
    // destination is released below.
    unsafe {
        let destination =
            CGImageDestinationCreateWithData(data_raw.cast(), kind_raw.cast(), 1, std::ptr::null());
        let destination = NonNull::new(destination)?;
        CGImageDestinationAddImage(destination.as_ptr(), image_raw.cast(), std::ptr::null());
        let done = CGImageDestinationFinalize(destination.as_ptr());
        drop(CFRetained::<CFType>::from_raw(destination.cast()));
        if !done {
            return None;
        }
    }
    let bytes: &CFData = &data;
    Some(bytes.to_vec())
}

pub fn capture(include_text: bool) -> Result<RawCapture, CaptureError> {
    if !CGPreflightScreenCaptureAccess() {
        return Err(CaptureError::ScreenPermission);
    }
    let window = front_window().ok_or(CaptureError::NoWindow)?;
    if window.pid == std::process::id() as i32 {
        return Err(CaptureError::OwnWindow);
    }
    // Read the text first, while the window is still in front and focused.
    let app_text = if include_text {
        app_text(window.pid)
    } else {
        TextOutcome::Off
    };
    let image = image_of(window.id).ok_or_else(|| {
        diagnostics::warn("window capture: Quartz returned no image");
        CaptureError::Failed
    })?;
    let png = png_of(&image).ok_or_else(|| {
        diagnostics::warn("window capture: could not encode the image");
        CaptureError::Failed
    })?;
    if png.len() > super::image::MAX_IMAGE_BYTES {
        return Err(CaptureError::Failed);
    }
    Ok(RawCapture {
        png,
        app_name: window.owner,
        window_title: window.title,
        app_text,
    })
}

fn copy_attribute(element: &CFType, name: &str) -> Option<CFRetained<CFType>> {
    let attribute = CFString::from_str(name);
    let attribute_raw: *const CFString = &*attribute;
    let element_raw: *const CFType = element;
    let mut value: *const c_void = std::ptr::null();
    // SAFETY: a live element and attribute; on success `value` is +1.
    let error = unsafe {
        AXUIElementCopyAttributeValue(element_raw.cast(), attribute_raw.cast(), &mut value)
    };
    if error != 0 {
        return None;
    }
    // SAFETY: the copy rule gives us the reference.
    NonNull::new(value as *mut CFType).map(|value| unsafe { CFRetained::from_raw(value) })
}

fn walk(element: &CFType, depth: usize, collector: &mut TextCollector) {
    if !collector.visit() {
        return;
    }
    for name in ["AXTitle", "AXValue", "AXDescription"] {
        if let Some(value) = copy_attribute(element, name) {
            if let Some(string) = value.downcast_ref::<CFString>() {
                collector.push(&string.to_string());
            }
        }
    }
    if depth >= text::MAX_DEPTH || collector.done() {
        return;
    }
    let Some(children) = copy_attribute(element, "AXChildren") else {
        return;
    };
    let Some(children) = children.downcast_ref::<CFArray>() else {
        return;
    };
    for index in 0..children.count() {
        if collector.done() {
            return;
        }
        // SAFETY: AXChildren is an array of AX elements, kept alive by it.
        let child = unsafe { children.value_at_index(index) } as *const CFType;
        if let Some(child) = unsafe { child.as_ref() } {
            walk(child, depth + 1, collector);
        }
    }
}

fn app_text(pid: i32) -> TextOutcome {
    if accessibility() != Permission::Granted {
        return TextOutcome::NotPermitted;
    }
    let (sender, receiver) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("rein-capture-ax".to_owned())
        .spawn(move || {
            // SAFETY: plain AX calls; each returned object is owned below.
            let app = unsafe {
                let system = AXUIElementCreateSystemWide();
                if let Some(system) = NonNull::new(system as *mut CFType) {
                    // Every AX message this process sends gives up quickly.
                    AXUIElementSetMessagingTimeout(system.as_ptr().cast(), 0.25);
                    drop(CFRetained::from_raw(system));
                }
                NonNull::new(AXUIElementCreateApplication(pid) as *mut CFType)
                    .map(|app| CFRetained::from_raw(app))
            };
            let Some(app) = app else {
                let _ = sender.send(None);
                return;
            };
            let Some(window) = copy_attribute(&app, "AXFocusedWindow") else {
                let _ = sender.send(None);
                return;
            };
            let mut collector = TextCollector::standard();
            walk(&window, 0, &mut collector);
            let _ = sender.send(Some(collector.finish()));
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
