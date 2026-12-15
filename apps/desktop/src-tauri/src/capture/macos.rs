//! macOS window capture (ADR-154).
//!
//! The window in front is the frontmost visible content window of the
//! frontmost app (`NSWorkspace`), picked from Quartz's on-screen list by
//! `select::front_window`; when that app has no such window, nothing is
//! captured, never another app's window. Its picture is taken first, with
//! `CGWindowListCreateImage` (needs Screen Recording), encoded to PNG with
//! ImageIO; its name and title come from the same list. App text is read
//! afterwards with the Accessibility API (needs Accessibility) on its own
//! thread, within `text::TEXT_BUDGET`, by `reader::read_window_text`: only
//! when the app's focused window is, beyond doubt, the captured one (the
//! same pid, Quartz window number, full title and frame, checked before and
//! after the walk), classifying each element before reading it. Text areas
//! give only the characters they show; secure fields, and elements whose
//! role could not be read, give nothing.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::mpsc;
use std::time::Instant;

use objc2_core_foundation::{
    CFArray, CFBoolean, CFData, CFDictionary, CFMutableData, CFNumber, CFRange, CFRetained,
    CFString, CFType, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGImage, CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess, CGWindowImageOption,
    CGWindowListCopyWindowInfo, CGWindowListOption,
};

use super::reader::{self, Ax, AxElement, Failed, Identity, Lookup, Observation, OneWalk, Unread};
use super::select::{self, Bounds, WindowRow};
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
    fn AXUIElementCopyAttributeValues(
        element: *const c_void,
        attribute: *const c_void,
        index: isize,
        max_values: isize,
        values: *mut *const c_void,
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
    fn AXUIElementGetPid(element: *const c_void, pid: *mut i32) -> i32;
    /// The Quartz window number behind an AX window. Not in the public
    /// headers, but stable since Mac OS X 10.6 and used by every window
    /// manager; when it fails, app text is left out.
    fn _AXUIElementGetWindow(element: *const c_void, window: *mut u32) -> i32;
    static kAXTrustedCheckOptionPrompt: *const c_void;
}

/// `kAXErrorAttributeUnsupported` and `kAXErrorNoValue`: the element has no
/// such attribute, which is an answer, unlike every other error.
const AX_ERROR_UNSUPPORTED: i32 = -25205;
const AX_ERROR_NO_VALUE: i32 = -25212;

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
            full_title: dictionary_value(entry, "kCGWindowName")
                .and_then(|value| value.downcast_ref::<CFString>())
                .and_then(|value| reader::normalize_title(&value.to_string())),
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
    let rows = window_rows();
    let window = select::front_window(&rows, frontmost_pid(), std::process::id() as i32)?;
    // Who the window is, from the same list the picture is taken from.
    let identity = select::capture_identity(&rows, &window);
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
    let app_text = match (include_text, identity) {
        (false, _) => TextOutcome::Off,
        (true, Some(identity)) => app_text(identity),
        (true, None) => {
            diagnostics::info(
                "window capture: the window's title is missing or shared; no app text",
            );
            if accessibility() == Permission::Granted {
                TextOutcome::Unavailable
            } else {
                TextOutcome::NotPermitted
            }
        }
    };
    Ok(RawCapture {
        png,
        app_name: window.owner,
        window_title: window.title,
        app_text,
    })
}

/// One attribute lookup, telling "no such attribute" from a failure.
fn lookup_attribute(element: &CFType, name: &str) -> Lookup<CFRetained<CFType>> {
    let attribute = CFString::from_str(name);
    let attribute_raw: *const CFString = &*attribute;
    let element_raw: *const CFType = element;
    let mut value: *const c_void = std::ptr::null();
    // SAFETY: a live element and attribute; on success `value` is +1.
    let error = unsafe {
        AXUIElementCopyAttributeValue(element_raw.cast(), attribute_raw.cast(), &mut value)
    };
    match error {
        0 => {}
        AX_ERROR_UNSUPPORTED | AX_ERROR_NO_VALUE => return Ok(None),
        _ => return Err(Failed),
    }
    // SAFETY: the copy rule gives us the reference.
    Ok(NonNull::new(value as *mut CFType).map(|value| unsafe { CFRetained::from_raw(value) }))
}

fn copy_attribute(element: &CFType, name: &str) -> Option<CFRetained<CFType>> {
    lookup_attribute(element, name).ok().flatten()
}

/// A string attribute; a value of another type is a failure.
fn lookup_string(element: &CFType, name: &str) -> Lookup<String> {
    match lookup_attribute(element, name)? {
        None => Ok(None),
        Some(value) => value
            .downcast_ref::<CFString>()
            .map(|value| Some(value.to_string()))
            .ok_or(Failed),
    }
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

/// The Quartz window number behind an AX window element.
fn window_number(element: &CFType) -> Option<u32> {
    let raw: *const CFType = element;
    let mut number = 0u32;
    // SAFETY: a live element and an out-parameter of the right size.
    let error = unsafe { _AXUIElementGetWindow(raw.cast(), &mut number) };
    (error == 0 && number != 0).then_some(number)
}

/// The process an AX element belongs to, as AX reports it.
fn element_pid(element: &CFType) -> Option<i32> {
    let raw: *const CFType = element;
    let mut pid = 0i32;
    // SAFETY: a live element and an out-parameter of the right size.
    let error = unsafe { AXUIElementGetPid(raw.cast(), &mut pid) };
    (error == 0 && pid > 0).then_some(pid)
}

/// The elements of an AX array attribute, each retained.
fn elements(element: &CFType, name: &str) -> Lookup<Vec<CFRetained<CFType>>> {
    let Some(value) = lookup_attribute(element, name)? else {
        return Ok(None);
    };
    let array = value.downcast_ref::<CFArray>().ok_or(Failed)?;
    let mut out = Vec::new();
    for index in 0..array.count() {
        // SAFETY: an array of AX elements, kept alive by it while we retain
        // each one.
        let child = unsafe { array.value_at_index(index) } as *mut CFType;
        if let Some(child) = NonNull::new(child) {
            out.push(unsafe { CFRetained::retain(child) });
        }
    }
    Ok(Some(out))
}

/// Child `index` of an AX element alone, never the whole list: one
/// `AXUIElementCopyAttributeValues` for one value. None past the end or on
/// a failure.
fn child_at(element: &CFType, index: usize) -> Option<CFRetained<CFType>> {
    let attribute = CFString::from_static_str("AXChildren");
    let attribute_raw: *const CFString = &*attribute;
    let element_raw: *const CFType = element;
    let mut values: *const c_void = std::ptr::null();
    // SAFETY: a live element and attribute; on success `values` is a +1
    // array, owned below.
    let error = unsafe {
        AXUIElementCopyAttributeValues(
            element_raw.cast(),
            attribute_raw.cast(),
            isize::try_from(index).ok()?,
            1,
            &mut values,
        )
    };
    if error != 0 {
        return None;
    }
    // SAFETY: the copy rule gives us the reference.
    let values = unsafe { CFRetained::<CFType>::from_raw(NonNull::new(values as *mut CFType)?) };
    let array = values.downcast_ref::<CFArray>()?;
    if array.count() < 1 {
        return None;
    }
    // SAFETY: an array of AX elements, alive while we retain the first.
    let child = unsafe { array.value_at_index(0) } as *mut CFType;
    NonNull::new(child).map(|child| unsafe { CFRetained::retain(child) })
}

/// The characters a text area shows now, never its whole buffer; nothing
/// more is asked once `deadline` passed.
fn visible_string(element: &CFType, deadline: Instant) -> Option<String> {
    let empty = CFRange {
        location: 0,
        length: 0,
    };
    let range: CFRange = ax_value(element, "AXVisibleCharacterRange", AX_VALUE_CF_RANGE, empty)?;
    if Instant::now() >= deadline {
        return None;
    }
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

/// An AX element, as `reader` reads it.
struct Element(CFRetained<CFType>);

impl AxElement for Element {
    fn role(&self) -> Lookup<String> {
        lookup_string(&self.0, "AXRole")
    }

    fn subrole(&self) -> Lookup<String> {
        lookup_string(&self.0, "AXSubrole")
    }

    fn string(&self, attribute: &str) -> Option<String> {
        lookup_string(&self.0, attribute).ok().flatten()
    }

    fn visible_string(&self, deadline: Instant) -> Option<String> {
        visible_string(&self.0, deadline)
    }

    fn child(&self, index: usize) -> Option<Self> {
        child_at(&self.0, index).map(Element)
    }
}

/// The app's focused window when the walk began, as `reader` checks it.
struct FocusedWindow {
    app: CFRetained<CFType>,
    window: CFRetained<CFType>,
}

impl reader::Window for FocusedWindow {
    type Node = Ax<Element>;

    fn observe(&self) -> Option<Observation> {
        let number = window_number(&self.window)?;
        // Still the app's focused window: the app has not moved on.
        let focused = copy_attribute(&self.app, "AXFocusedWindow")?;
        if window_number(&focused)? != number {
            return None;
        }
        let title = lookup_string(&self.window, "AXTitle")
            .ok()?
            .and_then(|title| reader::normalize_title(&title));
        // The app's other windows' titles. A list AX could not give (an
        // error, or no AXWindows at all) fails the observation: it is never
        // read as "no other window has this title".
        let others = elements(&self.app, "AXWindows").map(|windows| {
            windows.map(|windows| {
                windows
                    .iter()
                    .filter(|other| window_number(other) != Some(number))
                    .map(|other| lookup_string(other, "AXTitle"))
                    .collect()
            })
        });
        let same_title = reader::same_title_count(title.as_deref(), others)?;
        Some(Observation {
            identity: Identity {
                pid: i64::from(element_pid(&self.window)?),
                window: u64::from(number),
                title,
                frame: ax_bounds(&self.window),
            },
            same_title,
        })
    }

    fn root(&self) -> Option<Self::Node> {
        Some(Ax::new(Element(self.window.clone())))
    }
}

/// The one app-text walk this computer runs at a time.
static AX_WALK: OneWalk = OneWalk::new();

fn app_text(captured: Identity) -> TextOutcome {
    if accessibility() != Permission::Granted {
        return TextOutcome::NotPermitted;
    }
    let Ok(pid) = i32::try_from(captured.pid) else {
        return TextOutcome::Unavailable;
    };
    // One walk at a time: a slow app's walk that outlived the last wait
    // keeps this one from starting a second beside it.
    let Some(walking) = AX_WALK.begin() else {
        diagnostics::info(
            "window capture: the last capture's app text is still being read; no app text",
        );
        return TextOutcome::Unavailable;
    };
    let (sender, receiver) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("rein-capture-ax".to_owned())
        .spawn(move || {
            let _walking = walking;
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
                let _ = sender.send(Err(Unread::Failed));
                return;
            };
            let Some(window) = copy_attribute(&app, "AXFocusedWindow") else {
                let _ = sender.send(Err(Unread::Failed));
                return;
            };
            let focused = FocusedWindow { app, window };
            let _ = sender.send(reader::read_window_text(
                &captured,
                &focused,
                TextCollector::standard(),
            ));
        });
    if spawned.is_err() {
        return TextOutcome::Unavailable;
    }
    let wait = text::TEXT_BUDGET + std::time::Duration::from_millis(500);
    match receiver.recv_timeout(wait) {
        Ok(Ok(found)) if !found.text.is_empty() => TextOutcome::Included(found),
        Ok(Err(Unread::OtherWindow)) => {
            diagnostics::info(
                "window capture: the focused window is not, or is no longer, the captured one; no app text",
            );
            TextOutcome::Unavailable
        }
        _ => TextOutcome::Unavailable,
    }
}
