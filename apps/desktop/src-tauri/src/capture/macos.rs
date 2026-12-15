//! macOS window capture (ADR-154).
//!
//! The window in front is the frontmost visible content window of the
//! frontmost app (`NSWorkspace`), picked from Quartz's on-screen list by
//! `select::front_window`; when that app has no such window, nothing is
//! captured, never another app's window. Its picture is taken first, with
//! `CGWindowListCreateImage` (needs Screen Recording), encoded to PNG with
//! ImageIO; its name and title come from the same list. App text is read
//! afterwards with the Accessibility API (needs Accessibility) on its own
//! thread, within `text::TEXT_BUDGET`, and only when the app's focused
//! window is, beyond doubt, the captured one (`select::ax_window_matches`).
//! Text areas give only the characters they show, and secure fields
//! nothing.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::mpsc;

use objc2_core_foundation::{
    CFArray, CFBoolean, CFData, CFDictionary, CFMutableData, CFNumber, CFRange, CFRetained,
    CFString, CFType, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGImage, CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess, CGWindowImageOption,
    CGWindowListCopyWindowInfo, CGWindowListOption,
};

use super::select::{self, AxWindow, Bounds, WindowRow};
use super::text::{self, TextCollector, ValueRead};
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
    fn AXUIElementCopyParameterizedAttributeValue(
        element: *const c_void,
        attribute: *const c_void,
        parameter: *const c_void,
        value: *mut *const c_void,
    ) -> i32;
    fn AXUIElementSetMessagingTimeout(element: *const c_void, seconds: f32) -> i32;
    fn AXValueGetValue(value: *const c_void, kind: u32, out: *mut c_void) -> u8;
    fn AXValueCreate(kind: u32, value: *const c_void) -> *mut c_void;
    static kAXTrustedCheckOptionPrompt: *const c_void;
}

/// `AXValueType`s this file reads.
const AX_VALUE_CG_POINT: u32 = 1;
const AX_VALUE_CG_SIZE: u32 = 2;
const AX_VALUE_CF_RANGE: u32 = 4;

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

fn dictionary_value<'a>(dictionary: &'a CFDictionary, key: &str) -> Option<&'a CFType> {
    let key = CFString::from_str(key);
    let raw: *const CFString = &*key;
    // SAFETY: the dictionary holds CF objects; a missing key is null.
    let value = unsafe { dictionary.value(raw.cast()) };
    // SAFETY: a non-null value is a CF object the dictionary keeps alive.
    NonNull::new(value as *mut CFType).map(|value| unsafe { value.as_ref() })
}

fn number(dictionary: &CFDictionary, key: &str) -> Option<f64> {
    dictionary_value(dictionary, key)?
        .downcast_ref::<CFNumber>()?
        .as_f64()
}

fn string(dictionary: &CFDictionary, key: &str) -> Option<String> {
    let value = dictionary_value(dictionary, key)?.downcast_ref::<CFString>()?;
    text::clean_label(&value.to_string())
}

fn window_bounds(entry: &CFDictionary) -> Option<Bounds> {
    let frame = dictionary_value(entry, "kCGWindowBounds")?.downcast_ref::<CFDictionary>()?;
    Some(Bounds {
        x: number(frame, "X")?,
        y: number(frame, "Y")?,
        width: number(frame, "Width")?,
        height: number(frame, "Height")?,
    })
}

/// Quartz's on-screen windows, front to back, as rows for `select`.
fn window_rows() -> Vec<WindowRow> {
    let Some(list) = CGWindowListCopyWindowInfo(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
    ) else {
        return Vec::new();
    };
    let list: &CFArray = &list;
    let mut rows = Vec::new();
    for index in 0..list.count() {
        // SAFETY: Quartz's window list holds one dictionary per window.
        let entry = unsafe { list.value_at_index(index) } as *const CFDictionary;
        let Some(entry) = (unsafe { entry.as_ref() }) else {
            continue;
        };
        let whole = |key| {
            number(entry, key)
                .filter(|value| value.fract() == 0.0)
                .map(|value| value as i64)
        };
        let (Some(id), Some(pid), Some(layer), Some(bounds)) = (
            whole("kCGWindowNumber").and_then(|id| u32::try_from(id).ok()),
            whole("kCGWindowOwnerPID").and_then(|pid| i32::try_from(pid).ok()),
            whole("kCGWindowLayer"),
            window_bounds(entry),
        ) else {
            continue;
        };
        rows.push(WindowRow {
            id,
            pid,
            layer,
            // A window without an alpha entry is not known to be visible.
            alpha: number(entry, "kCGWindowAlpha").unwrap_or(0.0),
            bounds,
            owner: string(entry, "kCGWindowOwnerName"),
            title: string(entry, "kCGWindowName"),
        });
    }
    rows
}

/// The frontmost app's pid, as the Dock and the menu bar know it.
fn frontmost_pid() -> Option<i32> {
    let app = objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication()?;
    Some(app.processIdentifier())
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
    let window = select::front_window(&window_rows(), frontmost_pid(), std::process::id() as i32)?;
    // The picture first, before anything (the text walk) takes time in
    // which the window could change.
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
    let app_text = if include_text {
        app_text(&window)
    } else {
        TextOutcome::Off
    };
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

fn copy_string(element: &CFType, name: &str) -> Option<String> {
    let value = copy_attribute(element, name)?;
    value.downcast_ref::<CFString>().map(ToString::to_string)
}

/// Reads an `AXValue` of `kind` into `out`.
fn ax_value<T>(element: &CFType, name: &str, kind: u32, mut out: T) -> Option<T> {
    let value = copy_attribute(element, name)?;
    let raw: *const CFType = &*value;
    // SAFETY: `out` is the struct `kind` names; the value lives across the call.
    let ok = unsafe { AXValueGetValue(raw.cast(), kind, (&mut out as *mut T).cast()) };
    (ok != 0).then_some(out)
}

/// The window's frame as Accessibility reports it.
fn ax_bounds(window: &CFType) -> Option<Bounds> {
    let origin: CGPoint = ax_value(
        window,
        "AXPosition",
        AX_VALUE_CG_POINT,
        CGPoint::new(0.0, 0.0),
    )?;
    let size: CGSize = ax_value(window, "AXSize", AX_VALUE_CG_SIZE, CGSize::new(0.0, 0.0))?;
    Some(Bounds {
        x: origin.x,
        y: origin.y,
        width: size.width,
        height: size.height,
    })
}

/// The characters a text area shows now, never its whole buffer.
fn visible_string(element: &CFType) -> Option<String> {
    let empty = CFRange {
        location: 0,
        length: 0,
    };
    let range: CFRange = ax_value(element, "AXVisibleCharacterRange", AX_VALUE_CF_RANGE, empty)?;
    // SAFETY: AXValueCreate copies the range; the result is +1, owned below.
    let parameter = unsafe {
        let raw = AXValueCreate(AX_VALUE_CF_RANGE, (&range as *const CFRange).cast());
        CFRetained::<CFType>::from_raw(NonNull::new(raw as *mut CFType)?)
    };
    let attribute = CFString::from_static_str("AXStringForRange");
    let attribute_raw: *const CFString = &*attribute;
    let element_raw: *const CFType = element;
    let parameter_raw: *const CFType = &*parameter;
    let mut value: *const c_void = std::ptr::null();
    // SAFETY: live element, attribute and parameter; on success `value` is +1.
    let error = unsafe {
        AXUIElementCopyParameterizedAttributeValue(
            element_raw.cast(),
            attribute_raw.cast(),
            parameter_raw.cast(),
            &mut value,
        )
    };
    if error != 0 {
        return None;
    }
    // SAFETY: the copy rule gives us the reference.
    let value =
        NonNull::new(value as *mut CFType).map(|value| unsafe { CFRetained::from_raw(value) })?;
    value.downcast_ref::<CFString>().map(ToString::to_string)
}

fn walk(element: &CFType, depth: usize, collector: &mut TextCollector) {
    if !collector.visit() {
        return;
    }
    let role = copy_string(element, "AXRole");
    let subrole = copy_string(element, "AXSubrole");
    let secure = [role.as_deref(), subrole.as_deref()].contains(&Some("AXSecureTextField"));
    for name in ["AXTitle", "AXDescription"] {
        if let Some(value) = copy_string(element, name) {
            collector.push(&value);
        }
    }
    // Decided before any value is read.
    match text::value_read(secure, role.as_deref() == Some("AXTextArea")) {
        ValueRead::Skip => return,
        ValueRead::VisibleOnly => {
            if let Some(shown) = visible_string(element) {
                collector.push(&shown);
            }
        }
        ValueRead::Whole => {
            if let Some(value) = copy_string(element, "AXValue") {
                collector.push(&value);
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

/// Why the walk produced nothing.
enum Unread {
    /// The focused window is not, beyond doubt, the captured one.
    OtherWindow,
    Failed,
}

fn app_text(captured: &WindowRow) -> TextOutcome {
    if accessibility() != Permission::Granted {
        return TextOutcome::NotPermitted;
    }
    let captured = captured.clone();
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
                NonNull::new(AXUIElementCreateApplication(captured.pid) as *mut CFType)
                    .map(|app| CFRetained::from_raw(app))
            };
            let Some(app) = app else {
                let _ = sender.send(Err(Unread::Failed));
                return;
            };
            let Some(window) = copy_attribute(&app, "AXFocusedWindow") else {
                let _ = sender.send(Err(Unread::Failed));
                return;
            };
            let focused = AxWindow {
                pid: captured.pid,
                title: copy_string(&window, "AXTitle").and_then(|title| text::clean_label(&title)),
                bounds: ax_bounds(&window),
            };
            if !select::ax_window_matches(&captured, &focused) {
                let _ = sender.send(Err(Unread::OtherWindow));
                return;
            }
            let mut collector = TextCollector::standard();
            walk(&window, 0, &mut collector);
            let _ = sender.send(Ok(collector.finish()));
        });
    if spawned.is_err() {
        return TextOutcome::Unavailable;
    }
    let wait = text::TEXT_BUDGET + std::time::Duration::from_millis(500);
    match receiver.recv_timeout(wait) {
        Ok(Ok(found)) if !found.text.is_empty() => TextOutcome::Included(found),
        Ok(Err(Unread::OtherWindow)) => {
            diagnostics::info(
                "window capture: the focused window is not the captured one; no app text",
            );
            TextOutcome::Unavailable
        }
        _ => TextOutcome::Unavailable,
    }
}
