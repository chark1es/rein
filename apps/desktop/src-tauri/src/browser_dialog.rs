//! The dialogs a page in an agent's tab opens (ADR-275): `alert`, `confirm`,
//! `prompt` and, on Windows, the question before a page is left.
//!
//! The platform holds the page's script still until the dialog is answered,
//! so the shell keeps the platform's own answer handler (a deferral on
//! Windows, a completion block on a Mac) and tells the view, which asks the
//! agent or the person. Only an agent's tab is hooked: a person's tab keeps
//! the platform's behaviour.
//!
//! Everything here lives on the main thread, which owns the webviews. An
//! answer names the dialog it is for, so a late one never answers the next
//! dialog, and a tab that closes answers its dialog with Cancel first: WebKit
//! ends the app over a completion block nobody called.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

/// Longest message or prompt text passed on, in characters.
const MAX_TEXT: usize = 4_000;

/// A dialog a page opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opening {
    /// Unique in this app's run.
    pub id: u64,
    /// `alert`, `confirm`, `prompt` or `before_unload`, as the protocol's
    /// `BrowserDialogKind` spells them.
    pub kind: &'static str,
    pub message: String,
    pub default_text: Option<String>,
}

/// Answers the platform: OK or Cancel, and a prompt's text.
type Answer = Box<dyn FnOnce(bool, Option<String>)>;

struct Held {
    id: u64,
    answer: Answer,
}

thread_local! {
    /// The dialog each tab has open. Main thread only.
    static HELD: RefCell<HashMap<String, Held>> = RefCell::new(HashMap::new());
}

fn cut(text: &str) -> String {
    text.chars().take(MAX_TEXT).collect()
}

/// Keeps `answer` for `tab`'s dialog and returns the dialog's id. One still
/// open from before is cancelled: a page has one dialog at a time.
fn hold(tab: &str, answer: Answer) -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    // Answered outside the borrow: the page runs on at once and may open
    // another dialog.
    let before = HELD.with(|held| {
        held.borrow_mut()
            .insert(tab.to_owned(), Held { id, answer })
    });
    if let Some(before) = before {
        (before.answer)(false, None);
    }
    id
}

/// Answers `tab`'s dialog `id`. False when that dialog is no longer open.
fn settle(tab: &str, id: u64, accept: bool, text: Option<String>) -> bool {
    let held = HELD.with(|held| {
        let mut held = held.borrow_mut();
        match held.get(tab) {
            Some(open) if open.id == id => held.remove(tab),
            _ => None,
        }
    });
    match held {
        Some(held) => {
            (held.answer)(accept, text);
            true
        }
        None => false,
    }
}

/// Cancels whatever `tab` has open.
fn cancel(tab: &str) {
    let held = HELD.with(|held| held.borrow_mut().remove(tab));
    if let Some(held) = held {
        (held.answer)(false, None);
    }
}

#[cfg(any(target_os = "macos", windows))]
mod shell {
    use std::sync::Mutex;
    use std::time::Duration;

    use tauri::{AppHandle, Runtime};
    use tokio::sync::oneshot;

    use super::{Opening, cancel, settle};

    /// How long the main thread may take to do one of these.
    const MAIN_WAIT: Duration = Duration::from_secs(5);

    /// Tells the shell about each dialog `webview`'s page opens, through
    /// `report`, and lets [`answer`] answer it.
    pub async fn install<R: Runtime>(
        webview: &tauri::Webview<R>,
        tab: String,
        report: impl Fn(Opening) + Send + 'static,
    ) -> Result<(), String> {
        let (send, done) = oneshot::channel();
        let send = Mutex::new(Some(send));
        webview
            .with_webview(move |platform| {
                let result = super::platform::install(&platform, tab, Box::new(report));
                if let Some(send) = send.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    let _ = send.send(result);
                }
            })
            .map_err(|error| error.to_string())?;
        match tokio::time::timeout(MAIN_WAIT, done).await {
            Ok(Ok(result)) => result,
            _ => Err("the tab did not answer in time".into()),
        }
    }

    /// Answers a tab's dialog. An error when that dialog is gone.
    pub async fn answer<R: Runtime>(
        app: &AppHandle<R>,
        tab: String,
        id: u64,
        accept: bool,
        text: Option<String>,
    ) -> Result<(), String> {
        let (send, done) = oneshot::channel();
        app.run_on_main_thread(move || {
            let _ = send.send(settle(&tab, id, accept, text));
        })
        .map_err(|error| error.to_string())?;
        match tokio::time::timeout(MAIN_WAIT, done).await {
            Ok(Ok(true)) => Ok(()),
            Ok(_) => Err("that dialog is no longer open".into()),
            Err(_) => Err("the tab did not answer in time".into()),
        }
    }

    /// A tab is closing: cancels its dialog and lets go of its hook. Called
    /// before the webview is closed, so it runs first on the main thread.
    pub fn forget<R: Runtime>(app: &AppHandle<R>, tab: &str) {
        let tab = tab.to_owned();
        let _ = app.run_on_main_thread(move || {
            cancel(&tab);
            #[cfg(target_os = "macos")]
            super::platform::forget(&tab);
        });
    }
}

#[cfg(any(target_os = "macos", windows))]
pub use shell::{answer, forget, install};

#[cfg(windows)]
mod platform {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_SCRIPT_DIALOG_KIND, COREWEBVIEW2_SCRIPT_DIALOG_KIND_ALERT,
        COREWEBVIEW2_SCRIPT_DIALOG_KIND_BEFOREUNLOAD, COREWEBVIEW2_SCRIPT_DIALOG_KIND_CONFIRM,
        COREWEBVIEW2_SCRIPT_DIALOG_KIND_PROMPT,
    };
    use webview2_com::{ScriptDialogOpeningEventHandler, take_pwstr};
    use windows::core::{HSTRING, PWSTR};

    use super::{Opening, cut, hold};

    /// Hooks the tab's dialogs. Runs on the main thread (`with_webview`).
    pub fn install(
        platform: &tauri::webview::PlatformWebview,
        tab: String,
        report: Box<dyn Fn(Opening)>,
    ) -> Result<(), String> {
        let handler = ScriptDialogOpeningEventHandler::create(Box::new(move |_core, args| {
            let Some(args) = args else {
                return Ok(());
            };
            let mut kind = COREWEBVIEW2_SCRIPT_DIALOG_KIND_ALERT;
            let mut message = PWSTR::null();
            let mut default_text = PWSTR::null();
            // SAFETY: COM calls on the event's live arguments, on the main
            // thread; `take_pwstr` frees the strings WebView2 allocated.
            let (message, default_text, deferral) = unsafe {
                args.Kind(&mut kind)?;
                args.Message(&mut message)?;
                let message = take_pwstr(message);
                args.DefaultText(&mut default_text)?;
                (message, take_pwstr(default_text), args.GetDeferral()?)
            };
            let prompt = kind == COREWEBVIEW2_SCRIPT_DIALOG_KIND_PROMPT;
            let id = hold(
                &tab,
                Box::new(move |accept, text| {
                    // SAFETY: as above; the deferral keeps the arguments
                    // alive until it is completed. A tab that is going away
                    // may refuse, and then its page is gone too.
                    unsafe {
                        if accept {
                            if let Some(text) = text.filter(|_| prompt) {
                                let _ = args.SetResultText(&HSTRING::from(text));
                            }
                            let _ = args.Accept();
                        }
                        let _ = deferral.Complete();
                    }
                }),
            );
            report(Opening {
                id,
                kind: kind_name(kind),
                message: cut(&message),
                default_text: prompt.then(|| cut(&default_text)),
            });
            Ok(())
        }));
        // SAFETY: COM calls on the tab's live controller, on the main thread.
        unsafe {
            let core = platform
                .controller()
                .CoreWebView2()
                .map_err(|error| error.to_string())?;
            let mut token = 0;
            core.add_ScriptDialogOpening(&handler, &mut token)
                .map_err(|error| error.to_string())?;
            // Hooked first: with neither, a dialog would be cancelled unseen.
            core.Settings()
                .and_then(|settings| settings.SetAreDefaultScriptDialogsEnabled(false))
                .map_err(|error| error.to_string())
        }
    }

    fn kind_name(kind: COREWEBVIEW2_SCRIPT_DIALOG_KIND) -> &'static str {
        if kind == COREWEBVIEW2_SCRIPT_DIALOG_KIND_CONFIRM {
            "confirm"
        } else if kind == COREWEBVIEW2_SCRIPT_DIALOG_KIND_PROMPT {
            "prompt"
        } else if kind == COREWEBVIEW2_SCRIPT_DIALOG_KIND_BEFOREUNLOAD {
            "before_unload"
        } else {
            "alert"
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ptr::null_mut;

    use block2::Block;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject, Sel};
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
    use objc2_foundation::NSString;
    use objc2_web_kit::{WKFrameInfo, WKUIDelegate, WKWebView};

    use super::{Opening, cut, hold};

    thread_local! {
        /// Each hooked tab's delegate: a web view does not keep its own.
        static DELEGATES: RefCell<HashMap<String, Retained<DialogDelegate>>> =
            RefCell::new(HashMap::new());
    }

    struct Ivars {
        tab: String,
        report: Box<dyn Fn(Opening)>,
        /// The delegate the web view had: it answers everything but dialogs.
        before: Option<Retained<ProtocolObject<dyn WKUIDelegate>>>,
    }

    define_class!(
        /// Stands in front of a tab's UI delegate (wry's): it answers the
        /// three script dialogs, which wry leaves to WebKit's silent
        /// default, and passes every other message on.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = Ivars]
        struct DialogDelegate;

        unsafe impl NSObjectProtocol for DialogDelegate {}

        unsafe impl WKUIDelegate for DialogDelegate {
            #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
            fn alert(
                &self,
                _view: &WKWebView,
                message: &NSString,
                _frame: &WKFrameInfo,
                done: &Block<dyn Fn()>,
            ) {
                let done = done.copy();
                self.open("alert", message, None, move |_, _| done.call(()));
            }

            #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
            fn confirm(
                &self,
                _view: &WKWebView,
                message: &NSString,
                _frame: &WKFrameInfo,
                done: &Block<dyn Fn(Bool)>,
            ) {
                let done = done.copy();
                self.open("confirm", message, None, move |accept, _| {
                    done.call((Bool::new(accept),));
                });
            }

            #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
            fn prompt(
                &self,
                _view: &WKWebView,
                message: &NSString,
                default_text: Option<&NSString>,
                _frame: &WKFrameInfo,
                done: &Block<dyn Fn(*mut NSString)>,
            ) {
                let done = done.copy();
                let default_text = default_text.map(|text| text.to_string()).unwrap_or_default();
                let start = cut(&default_text);
                self.open("prompt", message, Some(start), move |accept, text| {
                    if accept {
                        // OK without other text keeps what the field had.
                        let text = NSString::from_str(&text.unwrap_or(default_text));
                        done.call((Retained::as_ptr(&text).cast_mut(),));
                    } else {
                        done.call((null_mut(),));
                    }
                });
            }
        }

        impl DialogDelegate {
            #[unsafe(method(respondsToSelector:))]
            fn responds(&self, selector: Sel) -> bool {
                // SAFETY: NSObject's own method, with its own argument.
                let own: bool = unsafe { msg_send![super(self), respondsToSelector: selector] };
                own || self
                    .ivars()
                    .before
                    .as_ref()
                    .is_some_and(|before| before.respondsToSelector(selector))
            }

            #[unsafe(method(forwardingTargetForSelector:))]
            fn forward(&self, _selector: Sel) -> *mut AnyObject {
                self.ivars().before.as_ref().map_or(null_mut(), |before| {
                    Retained::as_ptr(before).cast::<AnyObject>().cast_mut()
                })
            }
        }
    );

    impl DialogDelegate {
        fn new(mtm: MainThreadMarker, ivars: Ivars) -> Retained<Self> {
            let delegate = mtm.alloc::<Self>().set_ivars(ivars);
            // SAFETY: NSObject's plain initialiser.
            unsafe { msg_send![super(delegate), init] }
        }

        fn open(
            &self,
            kind: &'static str,
            message: &NSString,
            default_text: Option<String>,
            answer: impl FnOnce(bool, Option<String>) + 'static,
        ) {
            let ivars = self.ivars();
            let id = hold(&ivars.tab, Box::new(answer));
            (ivars.report)(Opening {
                id,
                kind,
                message: cut(&message.to_string()),
                default_text,
            });
        }
    }

    /// Hooks the tab's dialogs. Runs on the main thread (`with_webview`).
    pub fn install(
        platform: &tauri::webview::PlatformWebview,
        tab: String,
        report: Box<dyn Fn(Opening)>,
    ) -> Result<(), String> {
        let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
        // SAFETY: Tauri hands out the tab's live WKWebView on the main
        // thread, which owns it. The delegate is kept in `DELEGATES` until
        // the tab closes, and the web view's reference to it is weak.
        unsafe {
            let view: &WKWebView = &*platform.inner().cast::<WKWebView>();
            let delegate = DialogDelegate::new(
                mtm,
                Ivars {
                    tab: tab.clone(),
                    report,
                    before: view.UIDelegate(),
                },
            );
            view.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            DELEGATES.with(|kept| kept.borrow_mut().insert(tab, delegate));
        }
        Ok(())
    }

    pub fn forget(tab: &str) {
        let delegate = DELEGATES.with(|kept| kept.borrow_mut().remove(tab));
        drop(delegate);
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    type Log = Rc<RefCell<Vec<(bool, Option<String>)>>>;

    fn logged(log: &Log) -> Answer {
        let log = Rc::clone(log);
        Box::new(move |accept, text| log.borrow_mut().push((accept, text)))
    }

    #[test]
    fn a_dialog_is_answered_once_and_only_by_its_own_id() {
        let log = Log::default();
        let id = hold("a", logged(&log));
        assert!(!settle("a", id + 1, true, None), "another dialog's answer");
        assert!(!settle("b", id, true, None), "another tab's answer");
        assert!(log.borrow().is_empty());
        assert!(settle("a", id, true, Some("Ada".into())));
        assert!(!settle("a", id, false, None), "a second answer");
        assert_eq!(*log.borrow(), [(true, Some("Ada".into()))]);
    }

    #[test]
    fn closing_a_tab_or_opening_another_dialog_cancels_the_one_before() {
        let log = Log::default();
        let first = hold("c", logged(&log));
        let second = hold("c", logged(&log));
        assert_eq!(*log.borrow(), [(false, None)]);
        assert!(!settle("c", first, true, None));
        cancel("c");
        cancel("c");
        assert_eq!(*log.borrow(), [(false, None), (false, None)]);
        assert!(!settle("c", second, true, None));
    }

    #[test]
    fn an_answer_may_open_the_next_dialog_at_once() {
        let log = Log::default();
        let next = Rc::new(RefCell::new(0));
        let (inner, opened) = (Rc::clone(&log), Rc::clone(&next));
        let id = hold(
            "d",
            Box::new(move |_, _| *opened.borrow_mut() = hold("d", logged(&inner))),
        );
        assert!(settle("d", id, true, None));
        let second = *next.borrow();
        assert!(settle("d", second, true, None));
        assert_eq!(log.borrow().len(), 1);
    }

    #[test]
    fn long_words_are_cut() {
        assert_eq!(cut(&"é".repeat(MAX_TEXT + 5)).chars().count(), MAX_TEXT);
    }
}
