//! rein's shortcuts while a browser tab has the keyboard (ADR-259).
//!
//! A tab is a native webview of its own, so a key pressed in it never reaches
//! rein's view. The view names the chords it wants (`browser_keys`), and the
//! shell takes those, and only those, before the page sees them: a local
//! event monitor on macOS, WebView2's accelerator keys on Windows. Every other
//! key, copying and typing among them, stays the page's.
//!
//! It is done here and not by a script in the page, because a page must not
//! be able to run rein's commands: only a key the person pressed gets here.
//!
//! Chords are written as the view writes them (`formatChord` in
//! `lib/keybindings.ts`): `mod+shift+alt+key`, with ⌘ on macOS and Ctrl on
//! Windows as `mod`, and the physical key, so a layout or Shift never changes
//! which command a chord names.

// Linux has no browser tabs; the tables are still compiled there for the tests.
#![cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]

/// The chord for `key` with Shift and Alt as given; Cmd or Ctrl is held.
fn chord(key: &str, shift: bool, alt: bool) -> String {
    format!(
        "mod+{}{}{key}",
        if shift { "shift+" } else { "" },
        if alt { "alt+" } else { "" },
    )
}

/// The key a macOS virtual key code stands for (`HIToolbox/Events.h`, `kVK_*`).
#[cfg_attr(windows, allow(dead_code))]
fn mac_key(code: u16) -> Option<&'static str> {
    Some(match code {
        0 => "a",
        1 => "s",
        2 => "d",
        3 => "f",
        4 => "h",
        5 => "g",
        6 => "z",
        7 => "x",
        8 => "c",
        9 => "v",
        11 => "b",
        12 => "q",
        13 => "w",
        14 => "e",
        15 => "r",
        16 => "y",
        17 => "t",
        18 => "1",
        19 => "2",
        20 => "3",
        21 => "4",
        22 => "6",
        23 => "5",
        24 => "=",
        25 => "9",
        26 => "7",
        27 => "-",
        28 => "8",
        29 => "0",
        30 => "]",
        31 => "o",
        32 => "u",
        33 => "[",
        34 => "i",
        35 => "p",
        36 | 76 => "enter",
        37 => "l",
        38 => "j",
        39 => "'",
        40 => "k",
        41 => ";",
        42 => "\\",
        43 => ",",
        44 => "/",
        45 => "n",
        46 => "m",
        47 => ".",
        48 => "tab",
        49 => "space",
        50 => "`",
        51 => "backspace",
        117 => "delete",
        122 => "f1",
        120 => "f2",
        99 => "f3",
        118 => "f4",
        96 => "f5",
        97 => "f6",
        98 => "f7",
        100 => "f8",
        101 => "f9",
        109 => "f10",
        103 => "f11",
        111 => "f12",
        123 => "arrowleft",
        124 => "arrowright",
        125 => "arrowdown",
        126 => "arrowup",
        _ => return None,
    })
}

/// The key a Windows scan code stands for (set 1); `extended` tells an arrow
/// from the number pad's key with the same code.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn windows_key(scan: u32, extended: bool) -> Option<&'static str> {
    const DIGITS: [&str; 10] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"];
    const TOP: [&str; 12] = ["q", "w", "e", "r", "t", "y", "u", "i", "o", "p", "[", "]"];
    const HOME: [&str; 12] = ["a", "s", "d", "f", "g", "h", "j", "k", "l", ";", "'", "`"];
    const LOW: [&str; 11] = ["\\", "z", "x", "c", "v", "b", "n", "m", ",", ".", "/"];
    const FUNCTION: [&str; 10] = ["f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10"];
    if extended {
        return Some(match scan {
            0x1c => "enter",
            0x35 => "/",
            0x48 => "arrowup",
            0x4b => "arrowleft",
            0x4d => "arrowright",
            0x50 => "arrowdown",
            0x53 => "delete",
            _ => return None,
        });
    }
    let at = |keys: &[&'static str], first: u32| keys.get((scan - first) as usize).copied();
    match scan {
        0x02..=0x0b => at(&DIGITS, 0x02),
        0x0c => Some("-"),
        0x0d => Some("="),
        0x0e => Some("backspace"),
        0x0f => Some("tab"),
        0x10..=0x1b => at(&TOP, 0x10),
        0x1c => Some("enter"),
        0x1e..=0x29 => at(&HOME, 0x1e),
        0x2b..=0x35 => at(&LOW, 0x2b),
        0x39 => Some("space"),
        0x3b..=0x44 => at(&FUNCTION, 0x3b),
        0x57 => Some("f11"),
        0x58 => Some("f12"),
        _ => None,
    }
}

/// Takes the view's chords from `webview`, the page of `tab`, from now on.
#[cfg(any(target_os = "macos", windows))]
pub fn watch<R: tauri::Runtime>(app: &tauri::AppHandle<R>, webview: &tauri::Webview<R>, tab: &str) {
    let (app, tab) = (app.clone(), tab.to_owned());
    // Without it the page keeps every key, as before.
    let _ = webview.with_webview(move |platform| {
        #[cfg(target_os = "macos")]
        macos::watch(app, platform, tab);
        #[cfg(windows)]
        let _ = windows_keys::watch(app, platform, tab);
    });
}

/// Whether the view wants `chord` while a page has the keyboard. If so it is
/// told, once the platform's own key handling has returned.
#[cfg(any(target_os = "macos", windows))]
fn take<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    tab: &str,
    chord: String,
    repeat: bool,
) -> bool {
    use tauri::Manager;

    let Some(to_view) = app.state::<crate::browser::Browsers>().wants_key(&chord) else {
        return false;
    };
    // A held key runs its command once, and still never reaches the page.
    if !repeat {
        let (app, tab) = (app.clone(), tab.to_owned());
        tauri::async_runtime::spawn(async move {
            if to_view && let Some(view) = crate::main_view::webview(&app) {
                let _ = view.set_focus();
            }
            crate::browser::emit(&app, crate::browser::TabEvent::Key { tab, chord });
        });
    }
    true
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::RefCell;
    use std::ptr::NonNull;

    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2::rc::{Retained, Weak};
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSView};
    use tauri::{AppHandle, Runtime};

    thread_local! {
        /// The open tabs' pages, by tab; a closed one loads as nothing.
        static PAGES: RefCell<Vec<(String, Weak<NSView>)>> = const { RefCell::new(Vec::new()) };
        /// The local event monitor, kept for the app's lifetime.
        static MONITOR: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    }

    /// Runs on the main thread (`with_webview`).
    pub fn watch<R: Runtime>(
        app: AppHandle<R>,
        platform: tauri::webview::PlatformWebview,
        tab: String,
    ) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        // SAFETY: Tauri hands out the tab's live WKWebView, an NSView, on the
        // main thread, which owns it.
        let Some(page) = (unsafe { platform.inner().cast::<NSView>().as_ref() }) else {
            return;
        };
        PAGES.with_borrow_mut(|pages| {
            pages.retain(|(_, page)| page.load().is_some());
            pages.push((tab, Weak::new(page)));
        });
        if MONITOR.with_borrow(Option::is_some) {
            return;
        }
        let handler = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            // SAFETY: AppKit hands the monitor a live event.
            let key = unsafe { event.as_ref() };
            if pressed(&app, key, mtm) {
                std::ptr::null_mut()
            } else {
                event.as_ptr()
            }
        });
        // SAFETY: the handler returns the event it was given, or null to drop it.
        let monitor = unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler)
        };
        MONITOR.set(monitor);
    }

    /// Whether the view took this key press from a tab's page.
    fn pressed<R: Runtime>(app: &AppHandle<R>, key: &NSEvent, mtm: MainThreadMarker) -> bool {
        let held = key.modifierFlags();
        // Ctrl is not rein's modifier here, and with ⌘ it is another chord.
        if !held.contains(NSEventModifierFlags::Command)
            || held.contains(NSEventModifierFlags::Control)
        {
            return false;
        }
        let Some(name) = super::mac_key(key.keyCode()) else {
            return false;
        };
        let Some(tab) = page_with_keyboard(key, mtm) else {
            return false;
        };
        let chord = super::chord(
            name,
            held.contains(NSEventModifierFlags::Shift),
            held.contains(NSEventModifierFlags::Option),
        );
        super::take(app, &tab, chord, key.isARepeat())
    }

    /// The tab whose page has the keyboard in the key's window, if one does.
    fn page_with_keyboard(key: &NSEvent, mtm: MainThreadMarker) -> Option<String> {
        let responder = key.window(mtm)?.firstResponder()?;
        let view = responder.downcast::<NSView>().ok()?;
        PAGES.with_borrow(|pages| {
            pages
                .iter()
                .find(|(_, page)| page.load().is_some_and(|page| view.isDescendantOf(&page)))
                .map(|(tab, _)| tab.clone())
        })
    }
}

#[cfg(windows)]
mod windows_keys {
    use tauri::{AppHandle, Runtime};
    use webview2_com::AcceleratorKeyPressedEventHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_KEY_EVENT_KIND, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN,
        COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN, COREWEBVIEW2_PHYSICAL_KEY_STATUS,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, VK_CONTROL, VK_MENU, VK_RMENU, VK_SHIFT,
    };

    fn held(key: u16) -> bool {
        // SAFETY: reads this thread's key state; any code is allowed.
        unsafe { GetKeyState(i32::from(key)) < 0 }
    }

    /// Runs on the main thread (`with_webview`), where WebView2 calls back.
    pub fn watch<R: Runtime>(
        app: AppHandle<R>,
        platform: tauri::webview::PlatformWebview,
        tab: String,
    ) -> windows::core::Result<()> {
        let handler = AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else {
                return Ok(());
            };
            let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
            let mut key = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
            // SAFETY: COM reads into locals, on the event's own arguments.
            unsafe {
                args.KeyEventKind(&mut kind)?;
                args.PhysicalKeyStatus(&mut key)?;
            }
            let down = kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                || kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN;
            // AltGr reads as Ctrl with the right Alt: it types a character.
            if !down || !held(VK_CONTROL) || held(VK_RMENU) {
                return Ok(());
            }
            let Some(name) = super::windows_key(key.ScanCode, key.IsExtendedKey.as_bool()) else {
                return Ok(());
            };
            let chord = super::chord(name, held(VK_SHIFT), held(VK_MENU));
            if super::take(&app, &tab, chord, key.WasKeyDown.as_bool()) {
                // SAFETY: as above; the page and the browser never see the key.
                unsafe { args.SetHandled(true)? };
            }
            Ok(())
        }));
        let mut token = 0;
        // SAFETY: the tab's live controller, on its own thread. The handler
        // lives as long as the controller does.
        unsafe {
            platform
                .controller()
                .add_AcceleratorKeyPressed(&handler, &mut token)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chord_reads_as_the_view_writes_it() {
        assert_eq!(chord("k", false, false), "mod+k");
        assert_eq!(chord("n", true, false), "mod+shift+n");
        assert_eq!(chord("arrowdown", false, true), "mod+alt+arrowdown");
        assert_eq!(chord("0", true, true), "mod+shift+alt+0");
    }

    /// Both tables name every key a default binding uses, each once.
    #[test]
    fn both_tables_name_the_same_keys() {
        let mut keys: Vec<&str> = "a b c d e f g h i j k l m n o p q r s t u v w x y z \
            0 1 2 3 4 5 6 7 8 9 - = [ ] \\ ; ' ` , . / enter backspace delete space tab \
            arrowup arrowdown arrowleft arrowright f1 f2 f3 f4 f5 f6 f7 f8 f9 f10 f11 f12"
            .split_whitespace()
            .collect();
        keys.sort_unstable();
        let mut mac: Vec<&str> = (0..=127).filter_map(mac_key).collect();
        mac.sort_unstable();
        // Return, and the number pad's Enter.
        assert_eq!(mac.iter().filter(|key| **key == "enter").count(), 2);
        mac.dedup();
        assert_eq!(mac, keys);
        let mut windows: Vec<&str> = (0..=0xff)
            .flat_map(|scan| [windows_key(scan, false), windows_key(scan, true)])
            .flatten()
            .collect();
        windows.sort_unstable();
        windows.dedup();
        assert_eq!(windows, keys);
    }

    #[test]
    fn keys_sit_where_their_codes_say() {
        assert_eq!(mac_key(40), Some("k"));
        assert_eq!(mac_key(50), Some("`"));
        assert_eq!(windows_key(0x25, false), Some("k"));
        assert_eq!(windows_key(0x29, false), Some("`"));
        assert_eq!(windows_key(0x0b, false), Some("0"));
        assert_eq!(windows_key(0x35, false), Some("/"));
        // The number pad's 8, with Num Lock on, is no arrow.
        assert_eq!(windows_key(0x48, false), None);
        assert_eq!(windows_key(0x48, true), Some("arrowup"));
    }
}
