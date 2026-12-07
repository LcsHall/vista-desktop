//! The Platform tab's navigation guard: the wiring (v0.3.9). The rule itself
//! is the pure `logic::platform_tab_nav_decision` (platform_nav/logic.rs, with
//! its tests).
//!
//! Owner, 2026-12-07: a same-window link on the Platform home page turned the
//! PLATFORM tab itself into Interface. That tab can't be closed and must
//! always show Platform. Every top-level navigation of that tab now goes
//! through the rule:
//! - Platform pages, the Interface sign-in round trip, Amazon Connect sign-in
//!   and the Stripe / Instagram flows that return to Platform stay in the tab;
//! - anything else is cancelled and opened in the system browser;
//! - Interface's own dashboard straight after signing in (the post-login
//!   target was lost) restarts the Platform address instead, which runs
//!   Platform -> login -> exchange properly. At most once per RESTART_GAP.
//!
//! Only the Platform tab. Other tabs can be closed, and the pinned Phone tab
//! has its own recovery (phone_recovery), which rebuilds it from its owner's
//! /manage/<company>/voice whatever its page wandered to.
//!
//! Two hooks:
//! - `on_navigation` (Tauri's, = WebView2 NavigationStarting, redirects
//!   included) can cancel a navigation;
//! - `attach_soft_nav_watch` (WebView2 SourceChanged, Windows) sees
//!   same-document navigations (history.pushState: a Next.js router.push),
//!   which never reach on_navigation. Interface's login does
//!   `router.push('/dashboard')` when it has no Platform target, so that dump
//!   is caught here, after the fact, and answered the same way.

mod logic;

use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use tauri::{AppHandle, Manager, Url};

use self::logic::{may_restart_platform, platform_tab_nav_decision, NavDecision};
// Checked against lib.rs's own copies at compile time (lib.rs).
pub(crate) use self::logic::{PLATFORM_HOST, SENTINEL_PREFIX};

use super::{later, EXITING, PLATFORM_TAB, PRODUCTION_URL};

/// The Platform tab's page as this guard knows it: the last address it let
/// the tab go to, replaced by the committed address on every SourceChanged.
/// During a redirect chain (Platform -> /api/... -> facebook.com/dialog/oauth
/// -> facebook.com/login.php) the engine's own address is still the page the
/// chain started from, so the rule is judged against the chain's last hop.
static LAST: Mutex<Option<String>> = Mutex::new(None);
/// When the guard last restarted the Platform tab (ReloadPlatform).
static LAST_RESTART: Mutex<Option<Instant>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The page the rule compares against (see LAST); the engine's address only
/// before the first navigation was seen.
fn current_page(app: &AppHandle) -> Option<String> {
    let last = lock(&LAST).clone();
    last.or_else(|| {
        app.get_webview(PLATFORM_TAB)
            .and_then(|wv| wv.url().ok())
            .map(|u| u.to_string())
    })
}

/// A log line: the decision and the target's host, nothing else of it.
fn note(what: &str, decision: NavDecision, target: &str) {
    let host = logic::parts(target).map(|p| p.host).unwrap_or_default();
    eprintln!(
        "[vista-desktop:platform-nav] {what} {} host={host}",
        decision.word()
    );
}

/// Platform tab top-level navigation (after the bridge sentinels it handles
/// itself). True lets it go on. Runs inside the WebView2 callback: nothing is
/// created, destroyed or navigated here, only queued with `later`.
pub(crate) fn on_navigation(app: &AppHandle, target: &Url) -> bool {
    let current = current_page(app);
    let decision = platform_tab_nav_decision(current.as_deref(), target.as_str());
    match decision {
        NavDecision::Allow => {
            *lock(&LAST) = Some(target.as_str().to_string());
            true
        }
        NavDecision::Block => {
            note("nav", decision, target.as_str());
            false
        }
        NavDecision::ToBrowser => {
            note("nav", decision, target.as_str());
            open_in_browser(app, target.as_str().to_string());
            false
        }
        NavDecision::ReloadPlatform => {
            note("nav", decision, target.as_str());
            if claim_restart() {
                restart_platform(app);
            } else {
                // A second dump inside the gap: no loop. The tab stays on the
                // sign-in page; the Interface page opens in the browser.
                open_in_browser(app, target.as_str().to_string());
            }
            false
        }
    }
}

/// The Platform tab's document address changed (Windows SourceChanged).
/// `new_document` false = a same-document navigation (pushState / hash),
/// which on_navigation never saw: judged here. A new document already passed
/// on_navigation; it only updates LAST.
#[cfg_attr(not(windows), allow(dead_code))]
fn on_source_changed(app: &AppHandle, source: String, new_document: bool) {
    let prev = lock(&LAST).replace(source.clone());
    if new_document {
        return;
    }
    let decision = platform_tab_nav_decision(prev.as_deref(), &source);
    if decision == NavDecision::Allow {
        return;
    }
    // Already showing it (pushState can't be cancelled): put Platform back.
    note("same-document", decision, &source);
    if decision == NavDecision::ToBrowser {
        open_in_browser(app, source);
    }
    if claim_restart() {
        restart_platform(app);
    }
}

/// Take the one automatic restart allowed per RESTART_GAP.
fn claim_restart() -> bool {
    let now = Instant::now();
    let mut last = lock(&LAST_RESTART);
    if may_restart_platform(*last, now) {
        *last = Some(now);
        true
    } else {
        false
    }
}

/// Load the Platform address in the Platform tab again (a later main-thread
/// turn: never from inside the WebView2 callback).
fn restart_platform(app: &AppHandle) {
    later(app, |app| {
        if EXITING.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let Some(wv) = app.get_webview(PLATFORM_TAB) else {
            return;
        };
        match PRODUCTION_URL.parse::<Url>() {
            Ok(url) => {
                if let Err(e) = wv.navigate(url) {
                    eprintln!("[vista-desktop:platform-nav] restart navigate failed: {e}");
                }
            }
            Err(e) => eprintln!("[vista-desktop:platform-nav] bad PRODUCTION_URL: {e}"),
        }
    });
}

/// Open `url` in the system browser (or mail / phone app), off the callback.
/// Only http(s), mailto:, tel: and sms: ever get here (the rule blocks every
/// other scheme), so a page can never make the shell open a local file.
fn open_in_browser(app: &AppHandle, url: String) {
    later(app, move |_| {
        if let Err(e) = open::that_detached(&url) {
            let host = logic::parts(&url).map(|p| p.host).unwrap_or_default();
            eprintln!("[vista-desktop:platform-nav] failed to open host={host} in browser: {e}");
        }
    });
}

/// Watch the Platform tab's same-document navigations (see the module note).
/// The handler fires on the UI thread, only reads its arguments and queues
/// work; it lives as long as the web view (as the mic handler does). If it
/// fails to register, on_navigation still guards every real page load.
#[cfg(windows)]
pub(crate) fn attach_soft_nav_watch(app: &AppHandle) {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use webview2_com::{take_pwstr, SourceChangedEventHandler};
    use windows::core::{BOOL, PWSTR};

    let Some(webview) = app.get_webview(PLATFORM_TAB) else {
        return;
    };
    let app = app.clone();
    let result = webview.with_webview(move |platform_webview| {
        // SAFETY: WebView2 COM calls on the UI thread with_webview runs us on;
        // the handler fires on that thread too.
        unsafe {
            let core = match platform_webview.controller().CoreWebView2() {
                Ok(core) => core,
                Err(e) => {
                    eprintln!("[vista-desktop:platform-nav] CoreWebView2() failed: {e}");
                    return;
                }
            };
            let handler = SourceChangedEventHandler::create(Box::new(move |sender, args| {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    let (Some(sender), Some(args)) = (sender, args) else {
                        return;
                    };
                    let mut new_document = BOOL::default();
                    let _ = args.IsNewDocument(&mut new_document);
                    let mut source = PWSTR::null();
                    if sender.Source(&mut source).is_err() {
                        return;
                    }
                    let source = take_pwstr(source);
                    on_source_changed(&app, source, new_document.as_bool());
                }));
                Ok(())
            }));
            let mut token = 0i64;
            if let Err(e) = core.add_SourceChanged(&handler, &mut token) {
                eprintln!("[vista-desktop:platform-nav] add_SourceChanged failed: {e}");
            }
        }
    });
    if let Err(e) = result {
        eprintln!("[vista-desktop:platform-nav] with_webview failed: {e}");
    }
}
