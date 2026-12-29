//! Phone-tab self-recovery: the pure decision rules (v0.3.3; the payment-screen
//! guard on the automatic restart, and the same safety test for an update
//! install that had to wait for a call, v0.3.4).
//!
//! Plain data in, decisions out. No Tauri, no WebView2, no files and no clock
//! of its own (every function is handed `now`), so all of it runs under
//! `cargo test`: the tests are at the bottom, and CI runs them through
//! `src-tauri/tests/phone_recovery_logic.rs`, which includes this file by path
//! (that test binary links nothing of Tauri). The wiring that feeds these rules
//! from the app is `../phone_recovery.rs`.
//!
//! Panic safety (this runs on the UI thread, possibly mid-call):
//! - never `Instant - Duration` (it panics in the first minutes after a
//!   reboot): ages are `now.saturating_duration_since(t)`, deadlines `t + d`;
//! - no indexing into strings or slices; tables are `match`es with a
//!   catch-all arm.
//!
//! Nothing personal goes into a log line built here: path TEMPLATES (ids become
//! `:id`, digit runs `:n`), kind words, status codes, error names, durations
//! and counters only.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

// ─── Numbers (every timing in one place) ─────────────────────────────

/// How often the watchdog looks at the Phone tab.
pub const TICK: Duration = Duration::from_secs(5);
/// Probe cadence for a healthy Phone page.
pub const PERIOD: Duration = Duration::from_secs(60);
/// Never judge a page within this long of a navigation start (or creation).
pub const NAV_GRACE: Duration = Duration::from_secs(20);
/// The second "dead" answer must come at least this long after the first.
pub const CONFIRM_GAP: Duration = Duration::from_secs(10);
/// A VISTA document still not complete this long after it began loading
/// (ContentLoading), with no app running and no progress, is dead.
pub const LOAD_LIMIT: Duration = Duration::from_secs(45);
/// A navigation in flight this long is no longer just "loading" (the load
/// balancer may legitimately take up to its 60 s idle timeout).
pub const IN_FLIGHT_LIMIT: Duration = Duration::from_secs(75);
/// A probe with no answer after this long counts as "no answer". A late
/// answer still counts as a sign of life.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
/// Re-probe cadence while probes go unanswered.
pub const NO_ANSWER_RETRY: Duration = Duration::from_secs(15);
/// Re-probe cadence while a page is still loading.
pub const LOADING_RETRY: Duration = Duration::from_secs(10);
/// A page that answers nothing is rebuilt only after this long, never while a
/// call is flagged, and never once its softphone came up.
pub const UNRESPONSIVE_LIMIT: Duration = Duration::from_secs(120);
/// A call flag holds the verdict on a dead VISTA document with no app in it
/// (no Next runtime, no softphone hook, no Streams: nothing in it can carry a
/// call) at most this long; then the flag counts as stale (rule 2c).
pub const HOLD_MAX_NO_APP: Duration = Duration::from_secs(180);
/// The same for a later navigation that never commits (the document before it
/// may live on, carrying a call, until it commits).
pub const HOLD_MAX_STALLED: Duration = Duration::from_secs(900);
/// An owner with no Phone tab must be seen this long before the tab is
/// re-created (ensure_phone_tab's own replace gap is 1.5 s).
pub const MISSING_CONFIRM: Duration = Duration::from_secs(10);
/// Close-to-open gap of a rebuild (the page's own reconnect used 900 ms).
pub const REBUILD_GAP_MS: u64 = 2000;
/// A rebuild whose new tab never appeared is abandoned after this long.
pub const OPEN_LOST: Duration = Duration::from_secs(30);
/// Probe cadence of a dead tab while its rebuild waits.
pub const WAIT_PROBE: Duration = Duration::from_secs(15);
/// After the network comes back, the next rebuild waits at most this long...
pub const NET_BACK_DELAY: Duration = Duration::from_secs(3);
/// ...if the flip was seen within this long.
pub const NET_BACK_WINDOW: Duration = Duration::from_secs(120);
/// The backoff starts over only after the page stayed alive this long.
pub const STABLE_AFTER: Duration = Duration::from_secs(300);
/// After this many rebuilds in one dead streak, say the engine may be stuck.
pub const STUCK_AFTER: u32 = 3;
/// A navigation storm: this many starts...
pub const STORM_STARTS: usize = 10;
/// ...within this long stop renewing the grace.
pub const STORM_WINDOW: Duration = Duration::from_secs(300);
/// One "alive" probe line at most this often.
pub const HEARTBEAT_LOG: Duration = Duration::from_secs(1800);
/// The same not-alive probe line at most this often.
pub const REPEAT_LOG: Duration = Duration::from_secs(60);
/// Navigations remembered per web view.
pub const NAV_MEMORY: usize = 16;

// The automatic restart (owner decision 2026-11-23, "Only when safe").

/// Nobody has touched the computer for this long (Windows idle time).
pub const RESTART_IDLE_MS: u32 = 600_000;
/// The same while any VISTA web view shows a screen that can start a
/// card-reader charge (v0.3.4, is_payment_path): a charge still waiting on the
/// reader is recorded only by that page, so it gets an hour.
pub const RESTART_IDLE_PAYMENT_MS: u32 = 3_600_000;
/// At most one automatic restart per this long...
pub const RESTART_COOLDOWN_MS: u64 = 30 * 60 * 1000;
/// ...and at most RESTART_CAP of them within this long (kept on disk, so a
/// relaunch remembers them).
pub const RESTART_WINDOW_MS: u64 = 6 * 60 * 60 * 1000;
pub const RESTART_CAP: usize = 3;
/// Decision 3 (owner 2026-12-01): a Phone page whose app runs (Streams
/// loaded) but whose softphone has had no agent for this long is stuck. In a
/// running app only the first softphone comes up (11-23 diagnosis; owner's
/// laptop 11-28: ~180 rebuilds over 18 h, none worked), so VISTA restarts
/// itself once it is safe instead of rebuilding forever.
pub const SOFTPHONE_STUCK_LIMIT: Duration = Duration::from_secs(360);
/// ...or once the page asked for a fresh Phone tab this many times in a row
/// with no working softphone in between (an ask follows the page's own
/// recovery giving up, a softphone error, the 12-hour sign-in ending, or a
/// Reconnect press; a single ask never counts as stuck).
pub const SOFTPHONE_STUCK_ASKS: u32 = 2;
/// A gap this long between two "softphone down" sightings (sleep, an unpinned
/// tab, late answers) means nobody watched in between: the clock starts over.
pub const SOFTPHONE_DOWN_GAP: Duration = Duration::from_secs(140);
/// The voice page's path template (path_template of /manage/<company>/voice).
pub const VOICE_PATH_TPL: &str = "/manage/:id/voice";
/// A pending restart is re-checked this often.
pub const RESTART_CHECK: Duration = Duration::from_secs(30);
/// After a renderer exit a restart waits at least this long (a Windows
/// shutdown can end the engine before it ends the app).
pub const RESTART_MIN_PENDING_RENDERER: Duration = Duration::from_secs(60);
/// The same restart-hold line at most this often.
pub const HOLD_LOG_EVERY: Duration = Duration::from_secs(600);
/// The restart hand-off is honoured only this soon after it was written.
pub const HANDOFF_MAX_AGE_MS: u64 = 120_000;

// An update install that had to wait for a call (v0.3.4, phone_recovery.rs
// wait_for_install_moment): it waits for the restart's own safety test.

/// How often a waiting install looks at the call flags and at quitting.
pub const INSTALL_POLL: Duration = Duration::from_secs(1);
/// With no call and no ring, how often it asks the main thread for the test.
pub const INSTALL_CHECK_EVERY: Duration = Duration::from_secs(30);
/// The longest wait for that answer (a busy main thread): then it asks again
/// at the next check.
pub const INSTALL_ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// The shell's own sentinel URLs (lib.rs: the close, call and phone bridges).
pub const SENTINEL_PREFIX: &str = "https://vista-desktop.invalid/";
/// The Platform host (lib.rs PLATFORM_HOST is this one; PROBE_JS spells it
/// out too).
pub const PLATFORM_HOST: &str = "platform.vistainterface.com";

/// The liveness probe, run in the Phone tab's main frame with ExecuteScript.
/// Read-only: it never writes to the page and is not user activity. It
/// answers (as JSON):
/// - `k` page kind: `p` the Platform host, `v` another vistainterface.com host,
///   `b` about:blank, `e` any non-https page (Chromium's error page), `o` any
///   other https host, `x` the probe itself threw;
/// - `n` the Next.js runtime started (`window.next.version`, set by Next's
///   app bootstrap); `c` the voice page's own softphone hook exists
///   (`__VISTA_ANSWER_CALL`: the page defines it, never the shell); `q` Amazon's
///   Streams library is loaded (`connect.core`); `a` its agent arrived
///   (`connect.agent.initialized`: true once the softphone got its agent,
///   false again after a terminate, which a halted page always runs);
/// - `r` document.readyState; `s` this document's HTTP status; `t` how many
///   resources it has loaded so far (progress); `o` navigator.onLine;
/// - `p` the path, VISTA hosts only (templated at once, never stored).
///
/// A `/_next/static/` script tag is deliberately NOT a sign of life: a chunk
/// that failed during a deploy leaves exactly that on a dead page.
pub const PROBE_JS: &str = r#"(function(){try{var w=window,l=w.location,p=String(l.protocol),h=String(l.hostname).toLowerCase(),k='o';if(p==='about:'){k='b'}else if(p!=='https:'){k='e'}else if(h==='platform.vistainterface.com'){k='p'}else if(h==='vistainterface.com'||h.endsWith('.vistainterface.com')){k='v'}var n=false;try{var x=w.next;n=!!x&&typeof x==='object'&&typeof x.version==='string'}catch(e){}var c=false;try{c=typeof w.__VISTA_ANSWER_CALL==='function'}catch(e){}var q=false,a=false;try{var cn=w.connect;q=!!cn&&!!cn.core&&typeof cn.core==='object';a=!!cn&&!!cn.agent&&cn.agent.initialized===true}catch(e){}var s=null,t=null;try{var pf=w.performance,nv=pf.getEntriesByType('navigation');if(nv&&nv[0]&&typeof nv[0].responseStatus==='number'){s=nv[0].responseStatus}t=pf.getEntriesByType('resource').length}catch(e){}var o=null;try{o=w.navigator.onLine===true}catch(e){}return{k:k,n:n,c:c,q:q,a:a,r:String(w.document.readyState),s:s,t:t,o:o,p:(k==='p'||k==='v')?String(l.pathname).slice(0,200):''}}catch(e){return{k:'x'}}})()"#;

// ─── Pages and paths ─────────────────────────────────────────────────

/// What kind of page a URL (or a probe answer) is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageKind {
    Platform,
    Vista,
    Blank,
    Error,
    Other,
}

impl PageKind {
    pub fn word(self) -> &'static str {
        match self {
            PageKind::Platform => "platform",
            PageKind::Vista => "vista",
            PageKind::Blank => "blank",
            PageKind::Error => "error",
            PageKind::Other => "other",
        }
    }
}

/// The shell's own bridge navigation (never a page load; rule 1f).
pub fn is_sentinel(url: &str) -> bool {
    url.starts_with(SENTINEL_PREFIX)
}

/// Empty or about: is Blank; any non-https scheme (chrome-error:, edge:,
/// http:, data:) or an unparseable string is Error; https on the Platform host
/// is Platform, on vistainterface.com or one of its subdomains Vista, and on
/// any other host Other.
pub fn url_kind(url: &str) -> PageKind {
    let url = url.trim();
    if url.is_empty() {
        return PageKind::Blank;
    }
    let Some((scheme, rest)) = url.split_once(':') else {
        return PageKind::Error;
    };
    let scheme = scheme.to_ascii_lowercase();
    if scheme == "about" {
        return PageKind::Blank;
    }
    if scheme != "https" {
        return PageKind::Error;
    }
    let Some(rest) = rest.strip_prefix("//") else {
        return PageKind::Error;
    };
    let host = host_of(rest);
    if host.is_empty() {
        PageKind::Error
    } else if host == PLATFORM_HOST {
        PageKind::Platform
    } else if host == "vistainterface.com" || host.ends_with(".vistainterface.com") {
        PageKind::Vista
    } else {
        PageKind::Other
    }
}

/// The lower-cased host of "<authority>/<path>..." (no user info, no port).
fn host_of(after_slashes: &str) -> String {
    let authority = after_slashes
        .split(&['/', '?', '#'][..])
        .next()
        .unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    host_port
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// The path of an absolute URL: after the authority, before any ? or #.
fn path_of(url: &str) -> &str {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or("");
    let rest = rest.split(&['?', '#'][..]).next().unwrap_or("");
    rest.split_once('/').map(|(_, p)| p).unwrap_or("")
}

/// A PHI-safe path template: no query or fragment; a UUID segment becomes
/// `:id` and an all-digit one `:n`; a long, odd-character or token-like one
/// `:x`; any other digit run `:n`. At most 8 segments, then `/...`.
pub fn path_template(path: &str) -> String {
    let path = path.split(&['?', '#'][..]).next().unwrap_or("");
    let mut out = String::new();
    for (i, seg) in path.split('/').filter(|s| !s.is_empty()).enumerate() {
        if i == 8 {
            out.push_str("/...");
            break;
        }
        out.push('/');
        out.push_str(&segment_template(seg));
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

fn segment_template(seg: &str) -> String {
    if is_uuid(seg) {
        return ":id".to_string();
    }
    if seg.chars().all(|c| c.is_ascii_digit()) {
        return ":n".to_string();
    }
    let len = seg.chars().count();
    let plain = seg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-');
    if len > 40 || !plain || (len >= 16 && seg.chars().any(|c| c.is_ascii_digit())) {
        return ":x".to_string();
    }
    let mut out = String::new();
    let mut in_digits = false;
    for c in seg.chars() {
        if c.is_ascii_digit() {
            if !in_digits {
                out.push_str(":n");
            }
            in_digits = true;
        } else {
            in_digits = false;
            out.push(c);
        }
    }
    out
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.chars().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// Where a navigation goes, for the log: `platform:/manage/:id/voice`,
/// `vista:/login`, `blank`, `error` or `other` (never a foreign host, never a
/// query string).
pub fn log_target(url: &str) -> String {
    match url_kind(url) {
        PageKind::Platform => format!("platform:{}", path_template(path_of(url))),
        PageKind::Vista => format!("vista:{}", path_template(path_of(url))),
        kind => kind.word().to_string(),
    }
}

// ─── Navigation results ──────────────────────────────────────────────

/// What a NavigationCompleted means. Every non-Ok class only pulls the next
/// probe forward; none rebuilds by itself (rule 1b).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavClass {
    Ok,
    Server(u16),
    Network,
    Canceled,
    BlankAfterFailure,
    Other,
}

impl NavClass {
    /// A strong failure: the old document was replaced by an error page (or
    /// left blank), so nothing can live on in it.
    pub fn strong(self) -> bool {
        matches!(
            self,
            NavClass::Server(_) | NavClass::Network | NavClass::BlankAfterFailure
        )
    }

    pub fn word(self) -> String {
        match self {
            NavClass::Ok => "ok".to_string(),
            NavClass::Server(code) => format!("server-{code}"),
            NavClass::Network => "network".to_string(),
            NavClass::Canceled => "canceled".to_string(),
            NavClass::BlankAfterFailure => "blank".to_string(),
            NavClass::Other => "other".to_string(),
        }
    }
}

/// `ok` = IsSuccess, `err` = WebErrorStatus, `http` = HttpStatusCode (None on
/// a runtime without it), `source` = the kind of the web view's Source after
/// the navigation. CONNECTION_ABORTED and OPERATION_CANCELED also happen while
/// the old page lives on (a newer navigation, "Leave site?" answered Stay,
/// window.stop()), so they are only Canceled.
pub fn classify_nav(ok: bool, err: i32, http: Option<i32>, source: Option<PageKind>) -> NavClass {
    if let Some(code) = http {
        if (500..=599).contains(&code) {
            return NavClass::Server(code as u16);
        }
    }
    if ok {
        return NavClass::Ok;
    }
    if source == Some(PageKind::Blank) {
        return NavClass::BlankAfterFailure;
    }
    let no_response = matches!(http, None | Some(0));
    match err {
        // SERVER_UNREACHABLE, TIMEOUT, ERROR_HTTP_INVALID_SERVER_RESPONSE,
        // CONNECTION_RESET, DISCONNECTED, CANNOT_CONNECT, HOST_NAME_NOT_RESOLVED
        6 | 7 | 8 | 10 | 11 | 12 | 13 if no_response => NavClass::Network,
        // CONNECTION_ABORTED, OPERATION_CANCELED
        9 | 14 => NavClass::Canceled,
        _ => NavClass::Other,
    }
}

/// COREWEBVIEW2_WEB_ERROR_STATUS by number (webview2-com-sys 0.38.2).
pub fn web_error_name(code: i32) -> &'static str {
    match code {
        0 => "UNKNOWN",
        1 => "CERTIFICATE_COMMON_NAME_IS_INCORRECT",
        2 => "CERTIFICATE_EXPIRED",
        3 => "CLIENT_CERTIFICATE_CONTAINS_ERRORS",
        4 => "CERTIFICATE_REVOKED",
        5 => "CERTIFICATE_IS_INVALID",
        6 => "SERVER_UNREACHABLE",
        7 => "TIMEOUT",
        8 => "ERROR_HTTP_INVALID_SERVER_RESPONSE",
        9 => "CONNECTION_ABORTED",
        10 => "CONNECTION_RESET",
        11 => "DISCONNECTED",
        12 => "CANNOT_CONNECT",
        13 => "HOST_NAME_NOT_RESOLVED",
        14 => "OPERATION_CANCELED",
        15 => "REDIRECT_FAILED",
        16 => "UNEXPECTED_ERROR",
        17 => "VALID_AUTHENTICATION_CREDENTIALS_REQUIRED",
        18 => "VALID_PROXY_AUTHENTICATION_REQUIRED",
        _ => "OTHER",
    }
}

/// COREWEBVIEW2_PROCESS_FAILED_KIND by number (webview2-com-sys 0.38.2).
pub fn process_kind_name(kind: i32) -> &'static str {
    match kind {
        0 => "BROWSER_PROCESS_EXITED",
        1 => "RENDER_PROCESS_EXITED",
        2 => "RENDER_PROCESS_UNRESPONSIVE",
        3 => "FRAME_RENDER_PROCESS_EXITED",
        4 => "UTILITY_PROCESS_EXITED",
        5 => "SANDBOX_HELPER_PROCESS_EXITED",
        6 => "GPU_PROCESS_EXITED",
        7 => "PPAPI_PLUGIN_PROCESS_EXITED",
        8 => "PPAPI_BROKER_PROCESS_EXITED",
        9 => "UNKNOWN_PROCESS_EXITED",
        _ => "OTHER",
    }
}

// ─── The probe answer and the decisive judgement ─────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ready {
    Loading,
    Interactive,
    Complete,
    Unknown,
}

impl Ready {
    pub fn word(self) -> &'static str {
        match self {
            Ready::Loading => "loading",
            Ready::Interactive => "interactive",
            Ready::Complete => "complete",
            Ready::Unknown => "unknown",
        }
    }
}

/// A parsed probe answer (see PROBE_JS).
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeReport {
    pub kind: PageKind,
    /// `n`: the Next.js runtime started.
    pub next: bool,
    /// `c`: the voice page's softphone hook exists.
    pub hook: bool,
    /// `q`: Amazon's Streams library is loaded.
    pub streams: bool,
    /// `a`: the softphone's agent arrived (the softphone is up).
    pub agent: bool,
    pub ready: Ready,
    pub status: Option<u16>,
    pub resources: Option<u32>,
    pub online: Option<bool>,
    pub path_tpl: String,
}

impl ProbeReport {
    pub fn is_vista(&self) -> bool {
        matches!(self.kind, PageKind::Platform | PageKind::Vista)
    }

    /// The page for the log: its kind, plus the path template on a VISTA host.
    pub fn page_word(&self) -> String {
        if self.is_vista() {
            format!("{}:{}", self.kind.word(), self.path_tpl)
        } else {
            self.kind.word().to_string()
        }
    }
}

/// The probe's JSON (ExecuteScript's serialised result). None for anything
/// that is not a well-formed answer: "null", an `x` (the probe threw), garbage.
/// A None counts as "no answer", never as dead.
pub fn parse_probe(json: &str) -> Option<ProbeReport> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let obj = value.as_object()?;
    let kind = match obj.get("k").and_then(|x| x.as_str())? {
        "p" => PageKind::Platform,
        "v" => PageKind::Vista,
        "b" => PageKind::Blank,
        "e" => PageKind::Error,
        "o" => PageKind::Other,
        _ => return None,
    };
    let flag = |key: &str| obj.get(key).and_then(|x| x.as_bool()).unwrap_or(false);
    let ready = match obj.get("r").and_then(|x| x.as_str()) {
        Some("complete") => Ready::Complete,
        Some("interactive") => Ready::Interactive,
        Some("loading") => Ready::Loading,
        _ => Ready::Unknown,
    };
    let status = obj
        .get("s")
        .and_then(|x| x.as_u64())
        .filter(|s| (1..=999).contains(s))
        .map(|s| s as u16);
    let resources = obj
        .get("t")
        .and_then(|x| x.as_u64())
        .map(|t| t.min(u64::from(u32::MAX)) as u32);
    let online = obj.get("o").and_then(|x| x.as_bool());
    let path_tpl = match kind {
        PageKind::Platform | PageKind::Vista => {
            path_template(obj.get("p").and_then(|x| x.as_str()).unwrap_or(""))
        }
        _ => String::new(),
    };
    Some(ProbeReport {
        kind,
        next: flag("n"),
        hook: flag("c"),
        streams: flag("q"),
        agent: flag("a"),
        ready,
        status,
        resources,
        online,
        path_tpl,
    })
}

/// Why a page counts as dead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeadReason {
    /// about:blank past the grace.
    Blank,
    /// Chromium's own error page.
    ErrorPage,
    /// A VISTA document with no app running in it (the load balancer's 502
    /// page is exactly this, with status 502).
    NoApp(Option<u16>),
    /// A VISTA document that stopped loading half-way.
    StillLoading,
    /// Next's built-in error page: the marker, but a 5xx document.
    ServerError(u16),
    /// The newest navigation committed a failure (this class) and the page
    /// has not answered a probe since.
    Silent(NavClass),
    /// The web view never committed any document: its load failed without
    /// one, or is long overdue. Whatever its address says, no page is in it.
    NeverLoaded,
    /// A later navigation never committed and is long overdue (the document
    /// before it may still be there behind it).
    NavStalled,
}

impl DeadReason {
    pub fn word(self) -> String {
        match self {
            DeadReason::Blank => "blank".to_string(),
            DeadReason::ErrorPage => "error-page".to_string(),
            DeadReason::NoApp(Some(s)) => format!("no-app:{s}"),
            DeadReason::NoApp(None) => "no-app:-".to_string(),
            DeadReason::StillLoading => "still-loading".to_string(),
            DeadReason::ServerError(s) => format!("server-error:{s}"),
            DeadReason::Silent(class) => format!("silent:{}", class.word()),
            DeadReason::NeverLoaded => "never-loaded".to_string(),
            DeadReason::NavStalled => "nav-stalled".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Alive,
    Loading,
    Dead(DeadReason),
}

fn verdict_word(v: Verdict) -> String {
    match v {
        Verdict::Alive => "alive".to_string(),
        Verdict::Loading => "loading".to_string(),
        Verdict::Dead(r) => format!("dead:{}", r.word()),
    }
}

/// The decisive rule. `since_nav` = time since the last navigation start (or
/// the web view's creation), `since_content` = time since that navigation's
/// document began loading, `in_flight` = started and not completed.
///
/// A VISTA page with ANY sign of a running app (the voice page's hook,
/// Streams, or Next's runtime on a document that is not 5xx) is alive,
/// whatever its path: the page's own JavaScript handles softphone trouble.
/// A foreign https page is left alone. Nothing is judged inside the grace.
pub fn judge_probe(
    r: &ProbeReport,
    since_nav: Duration,
    since_content: Option<Duration>,
    in_flight: bool,
) -> Verdict {
    let vista = r.is_vista();
    let server_error = r.status.is_some_and(|s| (500..=599).contains(&s));
    if vista && (r.hook || r.streams) {
        return Verdict::Alive;
    }
    if vista && r.next && !server_error {
        return Verdict::Alive;
    }
    if r.kind == PageKind::Other {
        return Verdict::Alive;
    }
    if since_nav < NAV_GRACE || (in_flight && since_nav < IN_FLIGHT_LIMIT) {
        return Verdict::Loading;
    }
    if vista && r.next {
        return Verdict::Dead(DeadReason::ServerError(r.status.unwrap_or(500)));
    }
    match r.kind {
        PageKind::Blank => return Verdict::Dead(DeadReason::Blank),
        PageKind::Error => return Verdict::Dead(DeadReason::ErrorPage),
        _ => {}
    }
    // A VISTA document with no app running in it.
    if r.ready == Ready::Complete {
        return Verdict::Dead(DeadReason::NoApp(r.status));
    }
    let load_clock = since_content.unwrap_or(since_nav);
    if load_clock >= LOAD_LIMIT {
        Verdict::Dead(DeadReason::StillLoading)
    } else {
        Verdict::Loading
    }
}

// ─── Triggers, the call-flag hold and restart evidence ───────────────

/// Why a rebuild happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Dead(DeadReason),
    /// Probes went unanswered for UNRESPONSIVE_LIMIT (the page may be alive
    /// behind a dialog: never with a call flagged, never a restart).
    Unresponsive,
    /// The renderer (or the whole browser process) exited.
    RendererGone(i32),
    /// An owner, but no Phone tab at all.
    Missing,
    /// The page's own reconnect sentinel (3:30 AM refresh, Reconnect, ...).
    PageAsked,
    /// The page runs but its softphone stays down (Decision 3): never a
    /// rebuild trigger, only a restart reason.
    SoftphoneStuck,
}

impl Trigger {
    /// Only a confirmed dead tab ever sets the restart pending (never a page
    /// that asked, one that stopped answering, or a missing tab).
    pub fn arms_restart(self) -> bool {
        matches!(self, Trigger::Dead(_) | Trigger::RendererGone(_) | Trigger::SoftphoneStuck)
    }

    pub fn word(self) -> String {
        match self {
            Trigger::Dead(r) => format!("dead:{}", r.word()),
            Trigger::Unresponsive => "unresponsive".to_string(),
            Trigger::RendererGone(kind) => format!("renderer-gone:{}", process_kind_name(kind)),
            Trigger::Missing => "missing".to_string(),
            Trigger::PageAsked => "page-asked".to_string(),
            Trigger::SoftphoneStuck => "softphone-stuck".to_string(),
        }
    }
}

/// A death no live call could survive: no live page can be left in the tab,
/// so a stale call flag may go (rule 2c). While the call flag is up, only
/// these clear it and rebuild at once; anything else is held (the flag may be
/// real), for at most `hold_max`.
pub fn unambiguous(t: Trigger) -> bool {
    match t {
        Trigger::Dead(r) => match r {
            DeadReason::Blank
            | DeadReason::ErrorPage
            | DeadReason::ServerError(_)
            | DeadReason::Silent(_)
            | DeadReason::NeverLoaded => true,
            DeadReason::NoApp(status) => status.is_some_and(|s| s >= 400),
            DeadReason::StillLoading | DeadReason::NavStalled => false,
        },
        Trigger::RendererGone(_) | Trigger::Missing => true,
        Trigger::Unresponsive | Trigger::PageAsked | Trigger::SoftphoneStuck => false,
    }
}

/// How long a call flag may hold the verdict on this (not unambiguous) death
/// before the flag counts as stale. None: as long as the flag stays up (a page
/// that does not answer may be blocked by a dialog, still carrying a call).
pub fn hold_max(t: Trigger) -> Option<Duration> {
    match t {
        Trigger::Dead(DeadReason::NoApp(_)) | Trigger::Dead(DeadReason::StillLoading) => {
            Some(HOLD_MAX_NO_APP)
        }
        Trigger::Dead(DeadReason::NavStalled) => Some(HOLD_MAX_STALLED),
        _ => None,
    }
}

/// What a dead tab says about where the trouble is, for the restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// The app's own engine (a cut-off load, a blank tab, a dead renderer): a
    /// fresh process is the cure.
    Engine,
    /// The server answered with an error.
    Server,
    /// The network (or the server) could not be reached.
    Network,
    /// The document arrived but no app ran in it.
    Unclear,
}

impl Evidence {
    pub fn word(self) -> &'static str {
        match self {
            Evidence::Engine => "engine",
            Evidence::Server => "server",
            Evidence::Network => "network",
            Evidence::Unclear => "unclear",
        }
    }
}

/// Server, network and unclear evidence hold a restart until a page has
/// probed alive since (a relaunch into an outage would leave a dead Platform
/// tab and no Phone tab, with nothing to bring them back).
pub fn restart_evidence(t: Trigger, last_class: Option<NavClass>, online: Option<bool>) -> Evidence {
    if online == Some(false) {
        return Evidence::Network;
    }
    // The page answered alive with its app running: the server answers, and
    // the stuck softphone lives in this engine.
    if t == Trigger::SoftphoneStuck {
        return Evidence::Engine;
    }
    match last_class {
        Some(NavClass::Server(_)) => return Evidence::Server,
        Some(NavClass::Network) => return Evidence::Network,
        _ => {}
    }
    match t {
        Trigger::Dead(r) => match r {
            // A cut-off load (never committed) or a blank tab: the engine.
            DeadReason::Blank | DeadReason::NeverLoaded => Evidence::Engine,
            // A document that committed and then stalled, or a later
            // navigation that never commits: a slow or stalled server is as
            // likely as the engine, so wait for a page to answer first.
            DeadReason::StillLoading | DeadReason::NavStalled => Evidence::Unclear,
            DeadReason::ErrorPage => Evidence::Network,
            DeadReason::ServerError(_) => Evidence::Server,
            DeadReason::NoApp(Some(s)) if s >= 400 => Evidence::Server,
            DeadReason::NoApp(_) => Evidence::Unclear,
            DeadReason::Silent(class) => match class {
                NavClass::Server(_) => Evidence::Server,
                NavClass::BlankAfterFailure => Evidence::Engine,
                _ => Evidence::Network,
            },
        },
        Trigger::RendererGone(_) => Evidence::Engine,
        Trigger::Unresponsive | Trigger::Missing | Trigger::PageAsked => Evidence::Unclear,
        Trigger::SoftphoneStuck => Evidence::Engine,
    }
}

/// Rebuilds already started in this dead streak → the wait before the next:
/// 10 s, 30 s, 60 s, 2 min, then every 5 min.
pub fn backoff_delay(attempts: u32) -> Duration {
    Duration::from_secs(match attempts {
        0 => 10,
        1 => 30,
        2 => 60,
        3 => 120,
        _ => 300,
    })
}

// ─── Owners, URLs, time ──────────────────────────────────────────────

/// A VISTA id as the web app writes it (lib.rs is_vista_id calls this one).
pub fn is_vista_id(s: &str) -> bool {
    s.len() == 36 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// "<companyId>/<userId>" → the two ids, when both are VISTA ids.
pub fn split_owner(owner: &str) -> Option<(&str, &str)> {
    let (company, user) = owner.split_once('/')?;
    if is_vista_id(company) && is_vista_id(user) {
        Some((company, user))
    } else {
        None
    }
}

/// The always-on Phone tab's address for its owner.
pub fn voice_url_for_owner(owner: &str) -> Option<String> {
    let (company, _) = split_owner(owner)?;
    Some(format!("https://{PLATFORM_HOST}/manage/{company}/voice"))
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` for a Unix time in milliseconds.
pub fn utc_stamp(unix_ms: u128) -> String {
    let ms = (unix_ms % 1000) as u32;
    let secs = unix_ms / 1000;
    let days = (secs / 86_400) as i64;
    let sod = (secs % 86_400) as u32;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        sod / 3600,
        (sod / 60) % 60,
        sod % 60
    )
}

/// Days since 1970-01-01 → (year, month, day) (H. Hinnant's civil_from_days).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Windows idle time from two 32-bit tick counts (GetTickCount and
/// LASTINPUTINFO.dwTime). Both wrap every 49.7 days, so only wrapping math is
/// right: a 64-bit difference would make the PC look idle forever.
pub fn idle_ms(now_tick: u32, last_input_tick: u32) -> u32 {
    now_tick.wrapping_sub(last_input_tick)
}

// ─── Payment screens: the restart's idle check (v0.3.4) ──────────────

/// A Platform path (any query or fragment ignored) of a screen that can start
/// a card-reader (Stripe Terminal) charge. Such a screen polls the charge and
/// is the only thing that records the sale once the client taps (the charge
/// captures automatically), so closing it mid-charge leaves a charged card on
/// an unpaid sale. On Platform master (2026-11-24) exactly two screens call
/// terminal-start or reader-tip-ask: the POS (`/manage/<company>/pos`) and an
/// appointment checkout (`/manage/<company>/checkout/<appointment>`). Any
/// path below either counts too. Whole segments only: `/manage/x/position`,
/// `/manage/x/pos-reports`, `/manage/x/checkouts` and `/manage/pos` are not.
pub fn is_payment_path(path: &str) -> bool {
    let path = path.split(&['?', '#'][..]).next().unwrap_or("");
    let mut segs = path.split('/').filter(|s| !s.is_empty());
    // (A tuple's parts are evaluated left to right.)
    let (Some("manage"), Some(_company), Some(section)) = (segs.next(), segs.next(), segs.next())
    else {
        return false;
    };
    section == "pos" || section == "checkout"
}

// ─── Asking an open payment screen (owner 12-06) ─────────────────────
//
// An idle POS or checkout tab no longer holds a restart; a card being charged
// does. The page knows (platform lib/desktopCardIdle.ts): right before VISTA
// would close, every open payment screen is asked, and only a plain `true`
// from each of them, for the very address it still shows, lets the restart
// pass. No answer, an old page, a script error, a slow page, another word: all
// count as charging, which is the rule from before (the payment screen holds).

/// Run in a payment screen's main frame with ExecuteScript. Reads only.
pub const CARD_IDLE_JS: &str = "(function(){try{return location.origin==='https://platform.vistainterface.com'&&typeof window.__VISTA_CARD_IDLE==='function'&&window.__VISTA_CARD_IDLE()===true}catch(e){return false}})()";

/// How long an "idle" may be used. The restart is decided right after the last
/// answer comes in; anything later asks again.
pub const CARD_IDLE_FRESH: Duration = Duration::from_millis(1500);
/// How long the pages get to answer before the decision runs without them.
pub const CARD_IDLE_WAIT_MS: u64 = 1000;

/// The payment screens that just said no card is being charged. Any other
/// payment screen holds.
#[derive(Debug, Default)]
pub struct CardIdle {
    /// This round: an answer to an earlier question never counts.
    round: u64,
    /// Asked and not answered yet: (web view label, the address it showed).
    waiting: Vec<(String, String)>,
    /// Said idle: (label, address, when it was ASKED, so a slow answer is old).
    idle: Vec<(String, String, Instant)>,
    asked: Option<Instant>,
}

impl CardIdle {
    pub const fn new() -> Self {
        CardIdle {
            round: 0,
            waiting: Vec::new(),
            idle: Vec::new(),
            asked: None,
        }
    }

    /// A new question to these payment screens; every earlier answer is void.
    pub fn ask(&mut self, now: Instant, screens: Vec<(String, String)>) -> u64 {
        self.round += 1;
        self.waiting = screens;
        self.idle.clear();
        self.asked = Some(now);
        self.round
    }

    /// A question is out and not decided yet.
    pub fn asking(&self) -> bool {
        self.asked.is_some()
    }

    /// One screen's answer (ExecuteScript's JSON; None: the script failed).
    /// true: that was the last one, decide now. Only `true` counts as idle.
    pub fn answer(&mut self, round: u64, label: &str, json: Option<&str>) -> bool {
        if round != self.round {
            return false;
        }
        let Some(at) = self.waiting.iter().position(|(l, _)| l == label) else {
            return false;
        };
        let (label, address) = self.waiting.swap_remove(at);
        if let (Some("true"), Some(asked)) = (json.map(str::trim), self.asked) {
            self.idle.push((label, address, asked));
        }
        self.waiting.is_empty()
    }

    /// This round's decision is due (the last answer came, or the wait is
    /// over): true once per round.
    pub fn close(&mut self, round: u64) -> bool {
        if round != self.round || self.asked.is_none() {
            return false;
        }
        self.asked = None;
        self.waiting.clear();
        true
    }

    /// A payment screen may be closed: it said idle in the last moments and
    /// still shows the address it answered for.
    pub fn clear(&self, now: Instant, label: &str, address: &str) -> bool {
        self.idle.iter().any(|(l, a, asked)| {
            l == label
                && a == address
                && now
                    .checked_duration_since(*asked)
                    .is_some_and(|d| d <= CARD_IDLE_FRESH)
        })
    }
}

/// How long nobody must have touched the computer before an automatic
/// restart: 10 minutes, or an hour while a payment screen is open.
pub fn restart_idle_needed_ms(payment_open: bool) -> u32 {
    if payment_open {
        RESTART_IDLE_PAYMENT_MS
    } else {
        RESTART_IDLE_MS
    }
}

/// The idle step of the restart's safety check. None: idle long enough.
/// Otherwise the hold word: `idle-unknown` when Windows can't say (counts as
/// not idle), `payment-page` while a payment screen is open and its hour is not
/// up, `active` otherwise. A payment screen only ever postpones a restart.
pub fn idle_hold(idle: Option<u32>, payment_open: bool) -> Option<&'static str> {
    match idle {
        None => Some("idle-unknown"),
        Some(ms) if ms >= restart_idle_needed_ms(payment_open) => None,
        Some(_) if payment_open => Some("payment-page"),
        Some(_) => Some("active"),
    }
}

/// The automatic restart's whole safety test, in its order. None: VISTA may
/// close now. Otherwise the hold word: `call` (a call live or ringing), then
/// idle_hold's (`idle-unknown`, `payment-page`, `active`), then `shutdown`
/// (Windows shutting down or signing out). The restart and an update install
/// that had to wait for a call both use it (v0.3.4), so an update never closes
/// VISTA at a moment the restart could not. `payment_open` is asked only when
/// it can matter (no call, idle known and under an hour), `shutting_down` only
/// once everything else passed.
pub fn safety_hold(
    call_or_ringing: bool,
    idle: Option<u32>,
    payment_open: impl FnOnce() -> bool,
    shutting_down: impl FnOnce() -> bool,
) -> Option<&'static str> {
    if call_or_ringing {
        return Some("call");
    }
    let payment = idle.is_some_and(|ms| ms < RESTART_IDLE_PAYMENT_MS) && payment_open();
    if let Some(word) = idle_hold(idle, payment) {
        return Some(word);
    }
    if shutting_down() {
        return Some("shutdown");
    }
    None
}

/// The safety test for a restart the Phone page asks for (0.3.8; owner
/// 2026-12-04: after a person change or a Reconnect press, VISTA restarts
/// instead of starting a second softphone in the same running app). Someone
/// is at the computer (they just signed in or pressed Reconnect), so there is
/// no idle step. Like safety_hold otherwise, in its order: `call` (a call live
/// or ringing), `payment-page` (a screen that can start a card-reader charge
/// is open anywhere in VISTA: never closed under a charge), `shutdown`
/// (Windows shutting down or signing out). None: restart now. Held, the page
/// rebuilds the Phone tab as before. `payment_open` is asked only with no
/// call, `shutting_down` only once the rest passed.
pub fn page_restart_hold(
    call_or_ringing: bool,
    payment_open: impl FnOnce() -> bool,
    shutting_down: impl FnOnce() -> bool,
) -> Option<&'static str> {
    if call_or_ringing {
        return Some("call");
    }
    if payment_open() {
        return Some("payment-page");
    }
    if shutting_down() {
        return Some("shutdown");
    }
    None
}

/// The hold lines of an update install waiting for a safe moment: like the
/// restart's (hold_due), at most once per reason per 10 minutes, counting the
/// lines left out.
#[derive(Debug, Default)]
pub struct HoldLog {
    last: Option<(&'static str, Instant)>,
    suppressed: u32,
}

impl HoldLog {
    pub fn new() -> HoldLog {
        HoldLog::default()
    }

    /// Some(n): write the line for `word` now (n lines were left out since the
    /// last one). None: leave it out.
    pub fn due(&mut self, now: Instant, word: &'static str) -> Option<u32> {
        let due = match self.last {
            Some((w, t)) => w != word || now.saturating_duration_since(t) >= HOLD_LOG_EVERY,
            None => true,
        };
        if !due {
            self.suppressed = self.suppressed.saturating_add(1);
            return None;
        }
        self.last = Some((word, now));
        Some(std::mem::take(&mut self.suppressed))
    }
}

/// "update install held reason=<word> idle=<s|unknown>
/// [repeats-suppressed=<n>]": why a waiting install still waits.
pub fn install_held_line(word: &str, suppressed: u32, idle: Option<u32>) -> String {
    let idle = idle.map_or_else(|| "unknown".to_string(), |ms| format!("{}s", ms / 1000));
    let rep = if suppressed > 0 {
        format!(" repeats-suppressed={suppressed}")
    } else {
        String::new()
    };
    format!("update install held reason={word} idle={idle}{rep}")
}

// ─── The restart record (persisted) and the hand-off ─────────────────

/// Why the cooldown or the cap holds a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartHold {
    Cooldown { since_last_s: u64 },
    Cap { count: usize },
}

/// What reading the restart record gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryRead {
    Missing,
    Text(String),
    Unreadable,
}

/// The record's restart times (Unix ms), and whether the file must be
/// rewritten. A file that can't be read or parsed counts as "restarted just
/// now" (the cautious answer), and is rewritten so it heals.
pub fn history_from_read(read: &HistoryRead, now_ms: u64) -> (Vec<u64>, bool) {
    match read {
        HistoryRead::Missing => (Vec::new(), false),
        HistoryRead::Text(text) => match parse_history(text) {
            Some(list) => (list, false),
            None => (vec![now_ms], true),
        },
        HistoryRead::Unreadable => (vec![now_ms], true),
    }
}

pub fn parse_history(text: &str) -> Option<Vec<u64>> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let mut out = Vec::new();
    for item in value.as_array()? {
        out.push(item.as_u64()?);
    }
    Some(out)
}

pub fn history_json(list: &[u64]) -> String {
    serde_json::to_string(list).unwrap_or_else(|_| "[]".to_string())
}

/// Times in the future (the clock moved back) count as now; times older than
/// the window are dropped. Returns the list (sorted) and whether it changed.
pub fn normalize_history(raw: &[u64], now_ms: u64) -> (Vec<u64>, bool) {
    let mut changed = false;
    let mut out = Vec::new();
    for &t in raw {
        let t = if t > now_ms {
            changed = true;
            now_ms
        } else {
            t
        };
        if now_ms.saturating_sub(t) >= RESTART_WINDOW_MS {
            changed = true;
            continue;
        }
        out.push(t);
    }
    out.sort_unstable();
    (out, changed)
}

/// May VISTA restart itself now? Ok carries the record to write (with `now`
/// added): the caller must write it, and verify it, before restarting.
pub fn restart_decision(history: &[u64], now_ms: u64) -> Result<Vec<u64>, RestartHold> {
    let (list, _) = normalize_history(history, now_ms);
    if let Some(&last) = list.iter().max() {
        let since = now_ms.saturating_sub(last);
        if since < RESTART_COOLDOWN_MS {
            return Err(RestartHold::Cooldown {
                since_last_s: since / 1000,
            });
        }
    }
    if list.len() >= RESTART_CAP {
        return Err(RestartHold::Cap { count: list.len() });
    }
    let mut next = list;
    next.push(now_ms);
    Ok(next)
}

/// The one-shot hand-off a restart leaves for the next copy: whose Phone tab
/// to reopen (staff ids only), and when.
pub fn handoff_json(owner: &str, at_ms: u64) -> String {
    serde_json::json!({ "owner": owner, "at": at_ms }).to_string()
}

/// The hand-off's (company, user), only when it is fresh and well-formed.
pub fn parse_handoff(text: &str, now_ms: u64) -> Option<(String, String)> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let owner = value.get("owner")?.as_str()?;
    let at = value.get("at")?.as_u64()?;
    if at > now_ms.saturating_add(5_000) || now_ms.saturating_sub(at) > HANDOFF_MAX_AGE_MS {
        return None;
    }
    let (company, user) = split_owner(owner)?;
    Some((company.to_ascii_lowercase(), user.to_ascii_lowercase()))
}

// ─── Events, snapshot, actions ───────────────────────────────────────

/// NavigationStarting (the raw address is already reduced to a template).
#[derive(Debug, Clone)]
pub struct NavStart {
    pub id: u64,
    pub at: Instant,
    pub sentinel: bool,
    pub target: String,
    pub redirected: bool,
}

/// NavigationCompleted.
#[derive(Debug, Clone)]
pub struct NavDone {
    pub id: u64,
    pub at: Instant,
    pub ok: bool,
    pub err: i32,
    pub http: Option<i32>,
    pub source: Option<PageKind>,
}

/// ContentLoading: a document committed (`error_page`: Chromium's own).
#[derive(Debug, Clone)]
pub struct ContentEvt {
    pub id: u64,
    pub at: Instant,
    pub error_page: bool,
}

/// What came back from ExecuteScript.
#[derive(Debug, Clone)]
pub enum ProbeOutcome {
    Json(String),
    Failed(i32),
    NoWebview,
}

/// What the tick reads from TabState and the flags.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub exiting: bool,
    /// TabState.phone_owner.
    pub owner: Option<String>,
    /// The first Phone tab's label.
    pub phone: Option<String>,
    pub phone_pinned: bool,
    pub phone_has_webview: bool,
    pub call_active: bool,
}

/// What the rules ask the shell to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Probe { label: String, gen: u64, id: u64 },
    RunRebuild { id: u64, trigger: Trigger },
    ClearStaleCall,
    FinishSignOut,
    /// Check whether a restart is safe right now, and restart if it is.
    TryRestart,
    /// The rules held a pending restart (`word`: network, server, unclear).
    /// The shell logs it with the idle time and the cooldown state;
    /// `suppressed` = hold lines left out since the last one (throttle).
    RestartHeld { word: String, suppressed: u32 },
    Log(String),
}

fn log_action(msg: String) -> Action {
    Action::Log(msg)
}

// ─── The state machine ───────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Waiting { at: Instant },
    Closing { since: Instant },
}

#[derive(Debug, Clone)]
struct Rebuild {
    /// The ticket: the queued open step runs only while this is current.
    id: u64,
    trigger: Trigger,
    stage: Stage,
    expedited: bool,
}

#[derive(Debug, Clone, Copy)]
struct NavRec {
    id: u64,
    at: Instant,
    sentinel: bool,
}

#[derive(Debug, Clone, Copy)]
struct FailedCommit {
    id: u64,
    class: NavClass,
}

/// The Phone web view being watched (the latest one created).
#[derive(Debug, Clone)]
struct Cur {
    label: String,
    gen: u64,
    /// It is the pinned, always-on Phone tab (refreshed every tick).
    watched: bool,
    /// Creation time until a real NavigationStarting arrives.
    nav_started: Instant,
    /// Some(0) = the initial load (synthetic) until anything completes.
    nav_in_flight: Option<u64>,
    newest_real: Option<u64>,
    navs: VecDeque<NavRec>,
    recent_starts: VecDeque<Instant>,
    storm_logged: bool,
    /// Any document committed in this web view (ContentLoading, or a load OK).
    committed_any: bool,
    /// When the newest navigation's document began loading.
    content_at: Option<Instant>,
    /// The newest navigation committed a failure (error page, 5xx, blank).
    failed_commit: Option<FailedCommit>,
    last_class: Option<NavClass>,
    next_probe_at: Instant,
    /// The probe in flight: id, sent.
    probe: Option<(u64, Instant)>,
    /// The last probe that timed out (its late answer still counts as life).
    late_probe: Option<u64>,
    strikes: u32,
    first_strike_at: Option<Instant>,
    strike_resources: Option<u32>,
    no_answer_since: Option<Instant>,
    hold_logged: bool,
    /// The shell registered our NavigationStarting, ContentLoading and
    /// NavigationCompleted handlers on this web view. Without them silence
    /// proves nothing, so no "never loaded" or "stalled" verdict.
    hooks_ok: bool,
    /// The softphone came up in the current document (a probe saw its agent,
    /// or the page said available or call): never rebuilt for not answering.
    agent_seen: bool,
    agent_logged: bool,
    /// When a call flag first held this tab's dead verdict (cleared by any
    /// sign of life, a new navigation or a commit).
    held_since: Option<Instant>,
}

impl Cur {
    fn new(label: String, gen: u64, now: Instant, watched: bool) -> Cur {
        Cur {
            label,
            gen,
            watched,
            nav_started: now,
            nav_in_flight: Some(0),
            newest_real: None,
            navs: VecDeque::new(),
            recent_starts: VecDeque::new(),
            storm_logged: false,
            committed_any: false,
            content_at: None,
            failed_commit: None,
            last_class: None,
            next_probe_at: now + NAV_GRACE,
            probe: None,
            late_probe: None,
            strikes: 0,
            first_strike_at: None,
            strike_resources: None,
            no_answer_since: None,
            hold_logged: false,
            hooks_ok: false,
            agent_seen: false,
            agent_logged: false,
            held_since: None,
        }
    }

    fn reset_strikes(&mut self) {
        self.strikes = 0;
        self.first_strike_at = None;
        self.strike_resources = None;
    }

    fn storm(&self) -> bool {
        self.recent_starts.len() >= STORM_STARTS
    }

    /// `next_probe_at` moves earlier only, never inside the grace.
    fn probe_soon(&mut self, now: Instant) {
        let earliest = self.nav_started + NAV_GRACE;
        let soon = if now > earliest { now } else { earliest };
        if soon < self.next_probe_at {
            self.next_probe_at = soon;
        }
    }
}

fn judge_cur(cur: &Cur, report: &ProbeReport, now: Instant) -> Verdict {
    let since_nav = now.saturating_duration_since(cur.nav_started);
    let since_content = cur.content_at.map(|t| now.saturating_duration_since(t));
    judge_probe(report, since_nav, since_content, cur.nav_in_flight.is_some())
}

/// Silence (a probe with no answer) that is still a death. WebView2 holds a
/// script back until a navigation commits, so a hung or cut-off load can only
/// ever time out.
fn silent_death(cur: &Cur, since_nav: Duration) -> Option<DeadReason> {
    if since_nav < NAV_GRACE {
        return None;
    }
    // The newest navigation committed a failure (an error page, a 5xx, a
    // blank tab) and nothing newer started.
    if let Some(f) = cur
        .failed_commit
        .filter(|f| cur.newest_real.map_or(true, |n| n == f.id))
    {
        return Some(DeadReason::Silent(f.class));
    }
    // Without our load events, or before the first real navigation start,
    // silence proves nothing (the page may be fine and just not answering).
    let newest = cur.newest_real?;
    if !cur.hooks_ok {
        return None;
    }
    let overdue = cur.nav_in_flight == Some(newest)
        && cur.content_at.is_none()
        && since_nav >= IN_FLIGHT_LIMIT;
    if !cur.committed_any {
        // No document ever committed in this web view: its load failed
        // without one, or is long overdue. Whatever the address says, no page
        // can be in it.
        if overdue || cur.nav_in_flight.is_none() {
            return Some(DeadReason::NeverLoaded);
        }
        return None;
    }
    // A later navigation that never commits (the old document may live on).
    if overdue {
        return Some(DeadReason::NavStalled);
    }
    None
}

/// A restart waiting until it is safe.
#[derive(Debug, Clone)]
struct RestartPending {
    armed_at: Instant,
    trigger: Trigger,
    evidence: Evidence,
    /// A page probed alive since: the server answers.
    server_ok: bool,
    min_pending: Duration,
    last_check: Option<Instant>,
    last_hold: Option<(String, Instant)>,
    /// Hold lines left out since the last one written.
    suppressed: u32,
    /// The page (this web view generation) said "offline" at this time: a
    /// probe sent after it that sees the agent up means a break, not a jam.
    offline_at: Option<(u64, Instant)>,
}

/// Whether a restart-hold line for `word` is due: at most once per reason per
/// 10 minutes. Some(n) = due, with n lines left out since the last one.
fn hold_due(r: &mut RestartPending, now: Instant, word: &str) -> Option<u32> {
    let due = match &r.last_hold {
        Some((w, t)) => w != word || now.saturating_duration_since(*t) >= HOLD_LOG_EVERY,
        None => true,
    };
    if !due {
        r.suppressed = r.suppressed.saturating_add(1);
        return None;
    }
    r.last_hold = Some((word.to_string(), now));
    let left_out = r.suppressed;
    r.suppressed = 0;
    Some(left_out)
}

/// The watchdog's whole state. Only the main thread touches it.
pub struct Watch {
    cur: Option<Cur>,
    /// "<company>/<user>" the web app last asked for (ensure_phone_tab).
    wanted: Option<String>,
    /// Sign-out asked: never rebuild or re-create until the next ensure.
    signout_pending: bool,
    /// The ONE rebuild in flight.
    rebuild: Option<Rebuild>,
    /// Rebuilds started in this dead streak (drives the backoff).
    attempts: u32,
    alive_since: Option<Instant>,
    dead_since: Option<Instant>,
    missing_since: Option<Instant>,
    last_online: Option<bool>,
    net_back_at: Option<Instant>,
    stuck_logged: bool,
    /// Probe ids and rebuild tickets.
    seq: u64,
    last_probe_word: String,
    last_probe_log: Option<Instant>,
    idle_logged: bool,
    unpinned_logged: bool,
    restart: Option<RestartPending>,
    /// BROWSER_PROCESS_EXITED: every web view is gone; only a restart helps.
    engine_gone: bool,
    /// Decision 3: since when the softphone has been seen down (a voice page
    /// running with no agent, or a page asking for a fresh tab), and how many
    /// times the page asked, with no working softphone since. Survives
    /// rebuilds (the next softphone in this run is the stuck one).
    stuck_since: Option<Instant>,
    stuck_asks: u32,
    /// The last "softphone down" sighting (for SOFTPHONE_DOWN_GAP).
    stuck_last: Option<Instant>,
    /// A softphone worked earlier in this run of the app (never cleared until
    /// the process exits). Only then is a softphone that stays down the stuck
    /// kind a restart cures ("only the first softphone in a run comes up"); a
    /// first one that never came up (Connect down, no Connect user, a sign-in
    /// that needs a person) is left to the page.
    run_agent_seen: bool,
}

impl Default for Watch {
    fn default() -> Self {
        Watch::new()
    }
}

impl Watch {
    pub const fn new() -> Watch {
        Watch {
            cur: None,
            wanted: None,
            signout_pending: false,
            rebuild: None,
            attempts: 0,
            alive_since: None,
            dead_since: None,
            missing_since: None,
            last_online: None,
            net_back_at: None,
            stuck_logged: false,
            seq: 0,
            last_probe_word: String::new(),
            last_probe_log: None,
            idle_logged: false,
            unpinned_logged: false,
            restart: None,
            engine_gone: false,
            stuck_since: None,
            stuck_asks: 0,
            stuck_last: None,
            run_agent_seen: false,
        }
    }

    pub fn wanted(&self) -> Option<String> {
        self.wanted.clone()
    }

    /// Nobody is signed in for a Phone tab as far as the watchdog knows (a
    /// sign-out is pending, or the web app never asked for one).
    pub fn owner_gone(&self) -> bool {
        self.signout_pending || self.wanted.is_none()
    }

    /// The generation of the Phone web view being watched.
    pub fn cur_gen(&self) -> Option<u64> {
        self.cur.as_ref().map(|c| c.gen)
    }

    /// The pending restart's reason, if one is pending.
    pub fn restart_reason(&self) -> Option<String> {
        self.restart.as_ref().map(|r| r.trigger.word())
    }

    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// A probe line, throttled: the same word at most once per REPEAT_LOG
    /// ("alive" once per HEARTBEAT_LOG).
    fn probe_line(&mut self, now: Instant, word: &str, line: String) -> Option<Action> {
        let every = if word == "alive" { HEARTBEAT_LOG } else { REPEAT_LOG };
        let due = word != self.last_probe_word
            || self
                .last_probe_log
                .map_or(true, |t| now.saturating_duration_since(t) >= every);
        if !due {
            return None;
        }
        Some(self.note_probe_line(now, word, line))
    }

    /// A probe line that is always written (a strike: it counts towards a
    /// verdict), noted for the throttle.
    fn note_probe_line(&mut self, now: Instant, word: &str, line: String) -> Action {
        self.last_probe_word = word.to_string();
        self.last_probe_log = Some(now);
        log_action(line)
    }

    // ── Web views ──────────────────────────────────────────────────

    /// A Phone web view was created (attach, inside open_tab_ex). Only the
    /// always-on tab (`watched`) ends a rebuild: a tab opened from the sidebar
    /// meanwhile (unpinned) leaves the ticket to the open step, which adopts
    /// it as the always-on tab.
    pub fn on_webview_created(&mut self, now: Instant, label: &str, gen: u64, watched: bool) -> Vec<Action> {
        let mut out = vec![log_action(format!(
            "webview create gen={gen} tab={label} watched={}",
            watched as u8
        ))];
        self.cur = Some(Cur::new(label.to_string(), gen, now, watched));
        self.missing_since = None;
        self.engine_gone = false;
        // A new page: "alive" counts from its own first answer (rule 2d).
        self.alive_since = None;
        if watched {
            if let Some(rb) = self.rebuild.take() {
                let word = match rb.stage {
                    Stage::Closing { .. } => "rebuild opened",
                    Stage::Waiting { .. } => "rebuild superseded",
                };
                out.push(log_action(format!(
                    "{word} id={} gen={gen} trigger={}",
                    rb.id,
                    rb.trigger.word()
                )));
            }
        }
        out
    }

    /// Whether the shell's load-event handlers registered on web view `gen`.
    pub fn on_hooks(&mut self, gen: u64, ok: bool) -> Vec<Action> {
        match self.cur.as_mut() {
            Some(c) if c.gen == gen => {
                c.hooks_ok = ok;
                if ok {
                    Vec::new()
                } else {
                    vec![log_action(format!(
                        "hooks incomplete gen={gen}: silence alone never counts as dead here"
                    ))]
                }
            }
            _ => Vec::new(),
        }
    }

    /// The web view is going away (close_tab_impl): its events are stale.
    pub fn on_webview_closed(&mut self, label: &str) -> Vec<Action> {
        let gen = match &self.cur {
            Some(c) if c.label == label => c.gen,
            _ => return Vec::new(),
        };
        self.cur = None;
        vec![log_action(format!("webview close gen={gen} tab={label}"))]
    }

    // ── Page loads ─────────────────────────────────────────────────

    pub fn on_nav_starting(&mut self, gen: u64, s: NavStart) -> Vec<Action> {
        let mut out = Vec::new();
        let Some(cur) = self.cur.as_mut() else {
            return out;
        };
        if cur.gen != gen {
            return out;
        }
        if cur.navs.len() >= NAV_MEMORY {
            cur.navs.pop_front();
        }
        cur.navs.push_back(NavRec {
            id: s.id,
            at: s.at,
            sentinel: s.sentinel,
        });
        if s.sentinel {
            // The shell's own bridge navigation: never counts (rule 1f).
            return out;
        }
        while let Some(&t) = cur.recent_starts.front() {
            if s.at.saturating_duration_since(t) >= STORM_WINDOW {
                cur.recent_starts.pop_front();
            } else {
                break;
            }
        }
        cur.recent_starts.push_back(s.at);
        cur.newest_real = Some(s.id);
        cur.nav_in_flight = Some(s.id);
        cur.content_at = None;
        cur.failed_commit = None;
        if cur.storm() {
            // An error page that keeps reloading, a redirect loop: the grace
            // is no longer renewed, so a dead page still gets judged.
            if !cur.storm_logged {
                cur.storm_logged = true;
                out.push(log_action(format!("navigation storm gen={gen}")));
            }
        } else {
            cur.nav_started = s.at;
            cur.reset_strikes();
            cur.no_answer_since = None;
            cur.held_since = None;
            cur.next_probe_at = s.at + NAV_GRACE;
        }
        out.push(log_action(format!(
            "nav start gen={gen} nav={} to={} redirect={}",
            s.id, s.target, s.redirected as u8
        )));
        out
    }

    pub fn on_content_loading(&mut self, now: Instant, gen: u64, c: ContentEvt) -> Vec<Action> {
        let mut out = Vec::new();
        let Some(cur) = self.cur.as_mut() else {
            return out;
        };
        if cur.gen != gen {
            return out;
        }
        if cur.navs.iter().any(|n| n.id == c.id && n.sentinel) {
            return out;
        }
        cur.committed_any = true;
        let newest = cur.newest_real.map_or(true, |id| id == c.id);
        if newest {
            cur.content_at = Some(c.at);
            // A new document replaced the old one (and its softphone, if any).
            cur.agent_seen = false;
            cur.agent_logged = false;
            cur.held_since = None;
            if c.error_page {
                // The old document is gone: an error page committed in its place.
                if cur.failed_commit.map_or(true, |f| f.id != c.id) {
                    cur.failed_commit = Some(FailedCommit {
                        id: c.id,
                        class: NavClass::Network,
                    });
                }
                cur.probe_soon(now);
            }
        }
        out.push(log_action(format!(
            "content gen={gen} nav={} error-page={}",
            c.id, c.error_page as u8
        )));
        out
    }

    pub fn on_nav_completed(&mut self, now: Instant, gen: u64, d: NavDone) -> Vec<Action> {
        let mut out = Vec::new();
        let Some(cur) = self.cur.as_mut() else {
            return out;
        };
        if cur.gen != gen {
            return out;
        }
        let rec = cur.navs.iter().find(|n| n.id == d.id).copied();
        if rec.is_some_and(|r| r.sentinel) {
            return out;
        }
        if cur.nav_in_flight == Some(d.id) || cur.nav_in_flight == Some(0) {
            cur.nav_in_flight = None;
        }
        let class = classify_nav(d.ok, d.err, d.http, d.source);
        let newest = cur.newest_real.map_or(true, |id| id == d.id);
        if newest {
            cur.last_class = Some(class);
            if class == NavClass::Ok {
                cur.committed_any = true;
                cur.failed_commit = None;
            } else if class.strong() {
                cur.failed_commit = Some(FailedCommit { id: d.id, class });
            }
        }
        if class != NavClass::Ok {
            // Only a reason to look soon, never a rebuild by itself (rule 1b).
            cur.probe_soon(now);
        }
        let ms = rec.map_or_else(
            || "-".to_string(),
            |r| d.at.saturating_duration_since(r.at).as_millis().to_string(),
        );
        let http = d.http.map_or_else(|| "-".to_string(), |h| h.to_string());
        let source = d.source.map_or("-", |k| k.word());
        out.push(log_action(format!(
            "nav done gen={gen} nav={} ok={} http={http} err={} ms={ms} class={} source={source}",
            d.id,
            d.ok as u8,
            web_error_name(d.err),
            class.word()
        )));
        out
    }

    pub fn on_process_failed(&mut self, now: Instant, gen: u64, kind: i32, call_active: bool) -> Vec<Action> {
        let watched = match &self.cur {
            Some(c) if c.gen == gen => c.watched,
            _ => return Vec::new(),
        };
        let mut out = vec![log_action(format!(
            "process-failed gen={gen} kind={}",
            process_kind_name(kind)
        ))];
        match kind {
            // The renderer, or the whole browser process, exited: the page is
            // gone, every frame with it (the softphone's included).
            0 | 1 => {
                if !watched {
                    return out;
                }
                if kind == 0 {
                    self.engine_gone = true;
                }
                out.extend(self.verdict_dead(now, Trigger::RendererGone(kind), call_active));
            }
            // Unresponsive: probe right away, no verdict.
            2 => {
                if let Some(cur) = self.cur.as_mut() {
                    cur.next_probe_at = now;
                }
            }
            // A frame's renderer (the softphone frame, say) or a helper
            // process: the page is alive and handles its own frame.
            _ => {}
        }
        out
    }

    // ── Probes ─────────────────────────────────────────────────────

    pub fn on_probe_answer(
        &mut self,
        now: Instant,
        gen: u64,
        id: u64,
        outcome: ProbeOutcome,
        call_active: bool,
    ) -> Vec<Action> {
        let mut out = Vec::new();
        let (current, late, sent_at) = match &self.cur {
            Some(c) if c.gen == gen => {
                let current = c.probe.filter(|p| p.0 == id);
                (current.is_some(), c.late_probe == Some(id), current.map(|p| p.1))
            }
            _ => return out,
        };
        if !current && !late {
            return out;
        }
        let report = match &outcome {
            ProbeOutcome::Json(json) => parse_probe(json),
            _ => None,
        };
        // The softphone came up in this document.
        if report.as_ref().is_some_and(|r| r.agent && r.is_vista()) {
            if let Some(cur) = self.cur.as_mut() {
                cur.agent_seen = true;
            }
        }
        if late {
            // A late ANSWER proves the renderer still answers; a late error,
            // "null" or garbage proves nothing (it must not restart the
            // unresponsive clock). Never dead evidence; an alive answer counts
            // as alive.
            let verdict = match (&self.cur, &report) {
                (Some(c), Some(r)) => Some(judge_cur(c, r, now)),
                _ => None,
            };
            if let Some(cur) = self.cur.as_mut() {
                cur.late_probe = None;
                if report.is_some() {
                    cur.no_answer_since = None;
                    cur.hold_logged = false;
                }
            }
            out.push(log_action(format!(
                "probe late gen={gen} id={id} answered={}",
                report.is_some() as u8
            )));
            if verdict == Some(Verdict::Alive) {
                out.extend(self.on_alive(now));
            }
            return out;
        }
        let sent_at = sent_at.unwrap_or(now);
        if let Some(cur) = self.cur.as_mut() {
            cur.probe = None;
        }
        let Some(report) = report else {
            let why = match &outcome {
                ProbeOutcome::Json(_) => "garbled".to_string(),
                ProbeOutcome::Failed(hr) => format!("failed:{:#010x}", *hr as u32),
                ProbeOutcome::NoWebview => "no-webview".to_string(),
            };
            out.extend(self.no_answer(now, call_active, &why, id));
            return out;
        };
        let mut flipped = false;
        if let Some(online) = report.online {
            if self.last_online == Some(false) && online {
                self.net_back_at = Some(now);
                flipped = true;
                out.push(log_action("network back".to_string()));
            }
            self.last_online = Some(online);
        }
        let (verdict, strikes, holding) = match &self.cur {
            Some(c) => (judge_cur(c, &report, now), c.strikes, c.held_since.is_some()),
            None => return out,
        };
        let word = verdict_word(verdict);
        let base = format!(
            "probe gen={gen} id={id} verdict={word} page={} next={} hook={} streams={} agent={} ready={} status={} online={} res={}",
            report.page_word(),
            report.next as u8,
            report.hook as u8,
            report.streams as u8,
            report.agent as u8,
            report.ready.word(),
            report.status.map_or_else(|| "-".to_string(), |s| s.to_string()),
            report.online.map_or("-", |o| if o { "1" } else { "0" }),
            report.resources.map_or_else(|| "-".to_string(), |t| t.to_string()),
        );
        // A dead answer that counts as a strike is always written (with the
        // count after it, by on_dead_answer); repeats are throttled only while
        // a rebuild is pending or a call flag holds the verdict.
        let strike = matches!(verdict, Verdict::Dead(_)) && self.rebuild.is_none() && !holding;
        if !strike {
            if let Some(a) = self.probe_line(now, &word, format!("{base} strikes={strikes}")) {
                out.push(a);
            }
        }
        // The softphone's agent is up: after the page said "offline", that is
        // a break, and the softphone works (no restart needed).
        if report.agent && report.is_vista() {
            out.extend(self.agent_ready(gen, sent_at));
            out.extend(self.softphone_up(sent_at, "agent"));
        } else if verdict == Verdict::Alive
            && report.is_vista()
            && report.streams
            && report.path_tpl == VOICE_PATH_TPL
        {
            out.extend(self.softphone_down(now, "probe"));
        }
        match verdict {
            Verdict::Alive => out.extend(self.on_alive(now)),
            Verdict::Loading => {
                if let Some(cur) = self.cur.as_mut() {
                    cur.next_probe_at = now + LOADING_RETRY;
                }
            }
            Verdict::Dead(reason) => {
                let line = if strike { Some((word, base)) } else { None };
                out.extend(self.on_dead_answer(now, reason, &report, call_active, flipped, line))
            }
        }
        out
    }

    fn on_alive(&mut self, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        if let Some(cur) = self.cur.as_mut() {
            cur.reset_strikes();
            cur.no_answer_since = None;
            cur.hold_logged = false;
            cur.held_since = None;
            cur.next_probe_at = now + PERIOD;
        }
        let cancel = match &self.rebuild {
            Some(rb) if matches!(rb.stage, Stage::Waiting { .. }) && rb.trigger != Trigger::PageAsked => {
                Some(rb.id)
            }
            _ => None,
        };
        if let Some(id) = cancel {
            self.rebuild = None;
            out.push(log_action(format!("came back by itself id={id}")));
        }
        if let Some(t) = self.dead_since.take() {
            out.push(log_action(format!(
                "recovered after={} dead-for={}s",
                self.attempts,
                now.saturating_duration_since(t).as_secs()
            )));
        }
        if self.alive_since.is_none() {
            self.alive_since = Some(now);
        }
        let stable = self
            .alive_since
            .is_some_and(|t| now.saturating_duration_since(t) >= STABLE_AFTER);
        if self.attempts > 0 && stable {
            self.attempts = 0;
            self.stuck_logged = false;
            out.push(log_action("backoff reset".to_string()));
        }
        if let Some(r) = self.restart.as_mut() {
            if !r.server_ok {
                r.server_ok = true;
                out.push(log_action("restart pending: the server answers".to_string()));
            }
        }
        out
    }

    fn on_dead_answer(
        &mut self,
        now: Instant,
        reason: DeadReason,
        report: &ProbeReport,
        call_active: bool,
        flipped: bool,
        line: Option<(String, String)>,
    ) -> Vec<Action> {
        let mut out = Vec::new();
        self.alive_since = None;
        if self.rebuild.is_some() {
            if let Some(cur) = self.cur.as_mut() {
                cur.next_probe_at = now + WAIT_PROBE;
            }
            if flipped {
                if let Some(rb) = self.rebuild.as_mut() {
                    if let Stage::Waiting { at } = rb.stage {
                        if !rb.expedited {
                            let soon = now + NET_BACK_DELAY;
                            if soon < at {
                                rb.stage = Stage::Waiting { at: soon };
                            }
                            rb.expedited = true;
                            out.push(log_action("rebuild expedited reason=network-back".to_string()));
                        }
                    }
                }
            }
            return out;
        }
        // Count the strike (None: a document still loading made progress).
        let step = {
            let Some(cur) = self.cur.as_mut() else {
                return out;
            };
            let mut progressed = false;
            if reason == DeadReason::StillLoading {
                // Still loading counts only while it makes no progress.
                progressed = matches!(
                    (cur.strike_resources, report.resources),
                    (Some(before), Some(after)) if after > before
                );
                if progressed {
                    cur.reset_strikes();
                    cur.next_probe_at = now + LOADING_RETRY;
                } else {
                    cur.strike_resources = report.resources;
                }
            }
            if progressed {
                None
            } else {
                cur.strikes += 1;
                if cur.first_strike_at.is_none() {
                    cur.first_strike_at = Some(now);
                }
                cur.next_probe_at = now + CONFIRM_GAP;
                Some((cur.strikes, cur.first_strike_at.unwrap_or(now)))
            }
        };
        if let Some((word, base)) = line {
            let shown = step.map_or(0, |(s, _)| s);
            let a = self.note_probe_line(now, &word, format!("{base} strikes={shown}"));
            out.push(a);
        }
        if let Some((strikes, first)) = step {
            if strikes >= 2 && now.saturating_duration_since(first) >= CONFIRM_GAP {
                out.extend(self.verdict_dead(now, Trigger::Dead(reason), call_active));
            }
        }
        out
    }

    /// A probe failed or got no answer.
    fn no_answer(&mut self, now: Instant, call_active: bool, why: &str, id: u64) -> Vec<Action> {
        let mut out = Vec::new();
        let (gen, since, silent, strikes, holding, agent_seen) = {
            let Some(cur) = self.cur.as_mut() else {
                return out;
            };
            if cur.no_answer_since.is_none() {
                cur.no_answer_since = Some(now);
            }
            cur.next_probe_at = now + NO_ANSWER_RETRY;
            let since_nav = now.saturating_duration_since(cur.nav_started);
            (
                cur.gen,
                cur.no_answer_since.unwrap_or(now),
                silent_death(cur, since_nav),
                cur.strikes,
                cur.held_since.is_some(),
                cur.agent_seen,
            )
        };
        let word = format!("no-answer:{why}");
        let base = format!("probe gen={gen} id={id} verdict={word}");
        // Silence that counts as a strike is always written; repeats are
        // throttled.
        let strike = silent.is_some() && self.rebuild.is_none() && !holding;
        if !strike {
            if let Some(a) = self.probe_line(now, &word, format!("{base} strikes={strikes}")) {
                out.push(a);
            }
        }
        if self.rebuild.is_some() {
            return out;
        }
        if let Some(reason) = silent {
            let (strikes, first) = {
                let Some(cur) = self.cur.as_mut() else {
                    return out;
                };
                cur.strikes += 1;
                if cur.first_strike_at.is_none() {
                    cur.first_strike_at = Some(now);
                }
                cur.next_probe_at = now + CONFIRM_GAP;
                (cur.strikes, cur.first_strike_at.unwrap_or(now))
            };
            if strike {
                let a = self.note_probe_line(now, &word, format!("{base} strikes={strikes}"));
                out.push(a);
            }
            if strikes >= 2 && now.saturating_duration_since(first) >= CONFIRM_GAP {
                out.extend(self.verdict_dead(now, Trigger::Dead(reason), call_active));
            }
            return out;
        }
        if call_active {
            // A page that does not answer may still be carrying a call (the
            // softphone frame runs in its own process): the guard stays.
            let first_time = match self.cur.as_mut() {
                Some(c) => {
                    let first = !c.hold_logged;
                    c.hold_logged = true;
                    first
                }
                None => false,
            };
            if first_time {
                out.push(log_action(format!("no answer during a call: waiting gen={gen}")));
            }
            return out;
        }
        if now.saturating_duration_since(since) >= UNRESPONSIVE_LIMIT {
            if agent_seen {
                // The softphone came up in this page, and its frame runs in a
                // process of its own: it may still ring and answer while the
                // page's main frame is blocked (a dialog, a long task). A
                // rebuild would replace it with a later softphone, expected to
                // stay stuck. Keep probing.
                let first_time = match self.cur.as_mut() {
                    Some(c) => {
                        let first = !c.agent_logged;
                        c.agent_logged = true;
                        first
                    }
                    None => false,
                };
                if first_time {
                    out.push(log_action(format!(
                        "unresponsive gen={gen}: the softphone was up in this page, not rebuilt"
                    )));
                }
                return out;
            }
            out.extend(self.verdict_dead(now, Trigger::Unresponsive, call_active));
        }
        out
    }

    // ── Verdicts, rebuilds, the restart ────────────────────────────

    fn verdict_dead(&mut self, now: Instant, trigger: Trigger, call_active: bool) -> Vec<Action> {
        let mut out = Vec::new();
        // A flagged call keeps the page unless its death is unambiguous, or
        // the hold has lasted longer than such a page could hide a call
        // (rule 2c: a stale flag must not pin a dead tab forever).
        let mut expired = false;
        if call_active && !unambiguous(trigger) {
            let limit = hold_max(trigger);
            let held = self.cur.as_mut().map(|cur| {
                let first = cur.held_since.is_none();
                let since = *cur.held_since.get_or_insert(now);
                (cur.gen, since, first)
            });
            let (gen, since, first) = held.unwrap_or((0, now, true));
            let held_for = now.saturating_duration_since(since);
            expired = limit.is_some_and(|l| held_for >= l);
            if !expired {
                if let Some(cur) = self.cur.as_mut() {
                    cur.reset_strikes();
                    cur.next_probe_at = now + WAIT_PROBE;
                }
                if first {
                    let max = limit.map_or_else(|| "none".to_string(), |l| format!("{}s", l.as_secs()));
                    out.push(log_action(format!(
                        "held gen={gen} reason=call-flag trigger={} max={max}",
                        trigger.word()
                    )));
                }
                return out;
            }
            out.push(log_action(format!(
                "held expired gen={gen} trigger={} held-for={}s: the call flag counts as stale",
                trigger.word(),
                held_for.as_secs()
            )));
        }
        // The backoff resets only after a page stayed alive 5 minutes since
        // THIS death (rule 2d), whatever found it.
        self.alive_since = None;
        if self.dead_since.is_none() {
            self.dead_since = Some(now);
        }
        let gen = self
            .cur
            .as_ref()
            .map_or_else(|| "-".to_string(), |c| c.gen.to_string());
        out.push(log_action(format!(
            "dead gen={gen} reason={} call-flag={}",
            trigger.word(),
            call_active as u8
        )));
        if unambiguous(trigger) || expired {
            // No live page means no live call in it (rule 2c).
            out.push(Action::ClearStaleCall);
        }
        if let Some(cur) = self.cur.as_mut() {
            cur.reset_strikes();
            cur.no_answer_since = None;
            cur.held_since = None;
            cur.next_probe_at = now + WAIT_PROBE;
        }
        if self.signout_pending {
            // Finish the sign-out a stale call flag held up; never rebuild.
            out.push(Action::FinishSignOut);
            return out;
        }
        if trigger.arms_restart() {
            out.extend(self.arm_restart(now, trigger));
        }
        if self.engine_gone {
            out.push(log_action("rebuild skipped reason=browser-process-gone".to_string()));
            return out;
        }
        out.extend(self.schedule_rebuild(now, trigger));
        out
    }

    fn schedule_rebuild(&mut self, now: Instant, trigger: Trigger) -> Vec<Action> {
        let mut out = Vec::new();
        if self.rebuild.is_some() {
            return out;
        }
        let mut delay = backoff_delay(self.attempts);
        if let Some(t) = self.net_back_at.take() {
            if now.saturating_duration_since(t) <= NET_BACK_WINDOW && delay > NET_BACK_DELAY {
                delay = NET_BACK_DELAY;
            }
        }
        let id = self.next_seq();
        self.rebuild = Some(Rebuild {
            id,
            trigger,
            stage: Stage::Waiting { at: now + delay },
            expedited: false,
        });
        out.push(log_action(format!(
            "rebuild #{} scheduled in={}s trigger={} id={id}",
            self.attempts + 1,
            delay.as_secs(),
            trigger.word()
        )));
        if self.attempts >= STUCK_AFTER && !self.stuck_logged {
            self.stuck_logged = true;
            out.push(log_action(format!(
                "engine may be stuck: {} rebuilds have not brought the Phone page back (server down, or a stuck WebView2 engine that only a restart replaces)",
                self.attempts
            )));
        }
        out
    }

    fn arm_restart(&mut self, now: Instant, trigger: Trigger) -> Vec<Action> {
        let mut out = Vec::new();
        let (watched, last_class) = match &self.cur {
            Some(c) => (c.watched, c.last_class),
            None => (false, None),
        };
        if !watched {
            return out;
        }
        let evidence = restart_evidence(trigger, last_class, self.last_online);
        let renderer = matches!(trigger, Trigger::RendererGone(_));
        if let Some(r) = self.restart.as_mut() {
            // Already pending. A later death that points at the engine
            // upgrades evidence that still waits for the server (a server that
            // recovered, then rebuilt pages that keep dying in the engine):
            // otherwise the one cure for an engine fault would never come.
            if evidence == Evidence::Engine && r.evidence != Evidence::Engine {
                let was = r.evidence;
                r.evidence = Evidence::Engine;
                r.trigger = trigger;
                if renderer {
                    // At least a minute from now (a Windows shutdown can end
                    // the engine before it ends the app).
                    let need = now.saturating_duration_since(r.armed_at) + RESTART_MIN_PENDING_RENDERER;
                    if need > r.min_pending {
                        r.min_pending = need;
                    }
                }
                out.push(log_action(format!(
                    "restart evidence upgraded from={} to=engine reason={}",
                    was.word(),
                    trigger.word()
                )));
                if now.saturating_duration_since(r.armed_at) >= r.min_pending {
                    r.last_check = Some(now);
                    out.push(Action::TryRestart);
                }
            }
            return out;
        }
        let min_pending = if renderer {
            RESTART_MIN_PENDING_RENDERER
        } else {
            Duration::ZERO
        };
        let immediate = evidence == Evidence::Engine && min_pending == Duration::ZERO;
        self.restart = Some(RestartPending {
            armed_at: now,
            trigger,
            evidence,
            server_ok: false,
            min_pending,
            last_check: if immediate { Some(now) } else { None },
            last_hold: None,
            suppressed: 0,
            offline_at: None,
        });
        out.push(log_action(format!(
            "restart pending reason={} evidence={}",
            trigger.word(),
            evidence.word()
        )));
        if immediate {
            // Safe right now? Then restart instead of building a second
            // softphone that is expected to stay stuck.
            out.push(Action::TryRestart);
        }
        out
    }

    fn restart_tick(&mut self, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        let online = self.last_online;
        let Some(r) = self.restart.as_mut() else {
            return out;
        };
        if now.saturating_duration_since(r.armed_at) < r.min_pending {
            return out;
        }
        if r
            .last_check
            .is_some_and(|t| now.saturating_duration_since(t) < RESTART_CHECK)
        {
            return out;
        }
        r.last_check = Some(now);
        let hold = if online == Some(false) {
            Some("network")
        } else if r.evidence != Evidence::Engine && !r.server_ok {
            Some(r.evidence.word())
        } else {
            None
        };
        match hold {
            Some(word) => {
                if let Some(suppressed) = hold_due(r, now, word) {
                    out.push(Action::RestartHeld {
                        word: word.to_string(),
                        suppressed,
                    });
                }
            }
            None => out.push(Action::TryRestart),
        }
        out
    }

    /// The shell held a restart (a call, someone at the computer, the
    /// cooldown, ...): whether to log it (at most once per reason per 10 min),
    /// and how many hold lines were left out since the last one.
    pub fn restart_hold_due(&mut self, now: Instant, word: &str) -> Option<u32> {
        let r = self.restart.as_mut()?;
        hold_due(r, now, word)
    }

    /// The probe of web view `gen`, sent at `sent_at`, saw the softphone's
    /// agent up. That alone is not "ready": Streams marks the agent arrived
    /// for a wrong-person sign-in too, which the page then signs out of (the
    /// softphone after it is a later one in this run, expected stuck). It
    /// counts only after the same page said "offline" (a break: the agent is
    /// up; a page that gave up has none).
    fn agent_ready(&mut self, gen: u64, sent_at: Instant) -> Vec<Action> {
        let after_offline = self.restart.as_ref().is_some_and(|r| {
            r.offline_at
                .is_some_and(|(g, at)| g == gen && at <= sent_at)
        });
        if !after_offline {
            return Vec::new();
        }
        self.restart_ready("agent", sent_at)
    }

    /// A ready softphone cancels the pending restart, if the signal came after
    /// the restart was armed.
    fn restart_ready(&mut self, signal: &str, signal_at: Instant) -> Vec<Action> {
        let armed_at = match &self.restart {
            Some(r) => r.armed_at,
            None => return Vec::new(),
        };
        if signal_at < armed_at {
            return Vec::new();
        }
        self.restart = None;
        vec![log_action(format!("restart canceled reason=ready signal={signal}"))]
    }

    /// Decision 3: the softphone was seen down. Arms the restart once it has
    /// stayed down SOFTPHONE_STUCK_LIMIT, or the page asked for a fresh tab
    /// SOFTPHONE_STUCK_ASKS times, with no working softphone in between. The
    /// shell's safety test still decides when (no call or ring, nobody at the
    /// computer for 10 minutes, an hour on payment screens, the cooldown and
    /// the cap).
    fn softphone_down(&mut self, now: Instant, signal: &str) -> Vec<Action> {
        if self.signout_pending || !self.run_agent_seen || self.last_online == Some(false) {
            return Vec::new();
        }
        let gap = self
            .stuck_last
            .is_some_and(|t| now.saturating_duration_since(t) > SOFTPHONE_DOWN_GAP);
        if gap {
            self.stuck_since = None;
        }
        self.stuck_last = Some(now);
        let since = *self.stuck_since.get_or_insert(now);
        if self.restart.is_some() {
            return Vec::new();
        }
        let down_for = now.saturating_duration_since(since);
        if down_for < SOFTPHONE_STUCK_LIMIT && self.stuck_asks < SOFTPHONE_STUCK_ASKS {
            return Vec::new();
        }
        let mut out = vec![log_action(format!(
            "softphone stuck signal={signal} down-for={}s asks={}",
            down_for.as_secs(),
            self.stuck_asks
        ))];
        out.extend(self.arm_restart(now, Trigger::SoftphoneStuck));
        out
    }

    /// The softphone works (its agent is up at `at`): the stuck clock starts
    /// over, and a restart armed for a stuck softphone before `at` is no
    /// longer needed.
    fn softphone_up(&mut self, at: Instant, signal: &str) -> Vec<Action> {
        self.reset_stuck();
        self.run_agent_seen = true;
        let stuck = self
            .restart
            .as_ref()
            .is_some_and(|r| r.trigger == Trigger::SoftphoneStuck && at >= r.armed_at);
        if !stuck {
            return Vec::new();
        }
        self.restart = None;
        vec![log_action(format!("restart canceled reason=softphone-up signal={signal}"))]
    }

    fn reset_stuck(&mut self) {
        self.stuck_since = None;
        self.stuck_asks = 0;
        self.stuck_last = None;
    }

    fn go_idle(&mut self) -> Vec<Action> {
        let mut out = Vec::new();
        self.reset_stuck();
        if let Some(rb) = self.rebuild.take() {
            out.push(log_action(format!("rebuild canceled reason=signed-out id={}", rb.id)));
        }
        if self.restart.take().is_some() {
            out.push(log_action("restart canceled reason=signed-out".to_string()));
        }
        self.signout_pending = false;
        self.attempts = 0;
        self.missing_since = None;
        self.dead_since = None;
        self.wanted = None;
        self.stuck_logged = false;
        if !self.idle_logged {
            self.idle_logged = true;
            out.push(log_action("stop reason=no-owner".to_string()));
        }
        out
    }

    // ── The tick ───────────────────────────────────────────────────

    pub fn on_tick(&mut self, now: Instant, s: &Snapshot) -> Vec<Action> {
        let mut out = Vec::new();
        if s.exiting {
            return out;
        }
        if self.wanted.is_none() && s.owner.is_none() {
            out.extend(self.go_idle());
            return out;
        }
        self.idle_logged = false;
        if let Some(cur) = self.cur.as_mut() {
            cur.watched = s.phone_pinned && s.phone.as_deref() == Some(cur.label.as_str());
        }
        out.extend(self.restart_tick(now));

        // Rebuild progress.
        let pending = self.rebuild.as_ref().map(|rb| (rb.id, rb.trigger, rb.stage));
        if let Some((id, trigger, stage)) = pending {
            match stage {
                Stage::Waiting { at } if now >= at => {
                    if s.call_active && trigger != Trigger::PageAsked && !unambiguous(trigger) {
                        // A call flag came up during the wait, and this is a
                        // death a live call could survive: no rebuild (the
                        // probes decide again, the hold rules included).
                        self.rebuild = None;
                        out.push(log_action(format!("rebuild canceled reason=call id={id}")));
                    } else {
                        if let Some(rb) = self.rebuild.as_mut() {
                            rb.stage = Stage::Closing { since: now };
                        }
                        if trigger != Trigger::PageAsked {
                            self.attempts += 1;
                        }
                        out.push(Action::RunRebuild { id, trigger });
                        return out;
                    }
                }
                Stage::Waiting { .. } => {}
                Stage::Closing { since } => {
                    if now.saturating_duration_since(since) >= OPEN_LOST {
                        // open_tab_ex failed or deduped; "missing" takes over.
                        self.rebuild = None;
                        out.push(log_action(format!("rebuild lost id={id}")));
                    } else {
                        return out;
                    }
                }
            }
        }

        // An owner but no Phone tab at all.
        let phone = match (&s.phone, s.phone_has_webview) {
            (Some(label), true) => label.clone(),
            _ => {
                if self.signout_pending || self.rebuild.is_some() || self.engine_gone {
                    return out;
                }
                let since = *self.missing_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= MISSING_CONFIRM {
                    self.missing_since = None;
                    out.extend(self.verdict_dead(now, Trigger::Missing, s.call_active));
                }
                return out;
            }
        };
        self.missing_since = None;

        // Only the pinned, always-on tab is watched (nobody without phone
        // access ever gets one)...
        if !s.phone_pinned {
            if !self.unpinned_logged {
                self.unpinned_logged = true;
                out.push(log_action("unpinned phone tab: not watched".to_string()));
            }
            return out;
        }
        self.unpinned_logged = false;
        // ...and only once its web view is the one being followed.
        if !self.cur.as_ref().is_some_and(|c| c.label == phone) {
            return out;
        }

        // A probe that never came back.
        let timed_out = self
            .cur
            .as_ref()
            .and_then(|c| c.probe)
            .filter(|p| now.saturating_duration_since(p.1) >= PROBE_TIMEOUT)
            .map(|p| p.0);
        if let Some(id) = timed_out {
            if let Some(cur) = self.cur.as_mut() {
                cur.probe = None;
                cur.late_probe = Some(id);
            }
            out.extend(self.no_answer(now, s.call_active, "timeout", id));
        }

        // Probe when due (never inside the grace, unless navigations storm).
        let due = self.cur.as_ref().is_some_and(|c| {
            c.probe.is_none()
                && now >= c.next_probe_at
                && (now.saturating_duration_since(c.nav_started) >= NAV_GRACE || c.storm())
        });
        if due {
            let id = self.next_seq();
            if let Some(cur) = self.cur.as_mut() {
                cur.probe = Some((id, now));
                out.push(Action::Probe {
                    label: cur.label.clone(),
                    gen: cur.gen,
                    id,
                });
            }
        }
        out
    }

    // ── Hooks from the shell ───────────────────────────────────────

    /// Sign-out (close_phone_tabs): stop, even if a live call keeps the tab.
    pub fn on_signed_out(&mut self, _now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        self.signout_pending = true;
        self.wanted = None;
        self.reset_stuck();
        if let Some(rb) = self.rebuild.take() {
            out.push(log_action(format!("rebuild canceled reason=signed-out id={}", rb.id)));
        }
        if self.restart.take().is_some() {
            out.push(log_action("restart canceled reason=signed-out".to_string()));
        }
        out.push(log_action("signed out: watchdog stopped".to_string()));
        out
    }

    /// ensure_phone_tab: whether it should go ahead (false while our rebuild of
    /// this person's tab is already on its way).
    pub fn on_ensure(&mut self, now: Instant, owner: &str, current_owner: Option<&str>) -> (bool, Vec<Action>) {
        let mut out = Vec::new();
        self.signout_pending = false;
        let prev_wanted = self.wanted.replace(owner.to_string());
        let same = current_owner.is_none_or(|o| o == owner) || prev_wanted.as_deref() == Some(owner);
        let pending = self
            .rebuild
            .as_ref()
            .map(|rb| (matches!(rb.stage, Stage::Waiting { .. }), rb.expedited));
        if let Some((waiting, expedited)) = pending {
            if same {
                // The Platform tab just loaded, so the server answers: move a
                // long wait to now, once.
                if waiting && !expedited {
                    if let Some(rb) = self.rebuild.as_mut() {
                        rb.stage = Stage::Waiting { at: now };
                        rb.expedited = true;
                    }
                    out.push(log_action("ensure expedite".to_string()));
                }
                out.push(log_action("ensure skip (rebuild pending)".to_string()));
                return (false, out);
            }
            // Someone else's phone now: ensure replaces the tab, as before.
            self.reset_stuck();
            self.rebuild = None;
            self.attempts = 0;
            out.push(log_action("ensure owner=changed: rebuild canceled".to_string()));
            return (true, out);
        }
        // Check the kept tab now: how a Platform reload heals a dead Phone tab
        // that ensure keeps because its address is still the voice page.
        if let Some(cur) = self.cur.as_mut() {
            if cur.probe.is_none() && now.saturating_duration_since(cur.nav_started) >= NAV_GRACE {
                cur.probe_soon(now);
            }
        }
        if !same {
            self.reset_stuck();
        }
        out.push(log_action(format!(
            "ensure proceed owner={}",
            if same { "same" } else { "changed" }
        )));
        (true, out)
    }

    /// The page's own reconnect sentinel: a ticket for an immediate rebuild,
    /// or None (one is already pending, or the person signed out).
    pub fn on_page_reconnect(&mut self, now: Instant) -> (Option<u64>, Vec<Action>) {
        let mut out = Vec::new();
        if self.signout_pending {
            out.push(log_action("page reconnect after sign-out: finishing the sign-out".to_string()));
            out.push(Action::FinishSignOut);
            return (None, out);
        }
        if self.rebuild.is_some() {
            out.push(log_action("page reconnect ignored: rebuild pending".to_string()));
            return (None, out);
        }
        let id = self.next_seq();
        self.rebuild = Some(Rebuild {
            id,
            trigger: Trigger::PageAsked,
            stage: Stage::Closing { since: now },
            expedited: true,
        });
        out.push(log_action(format!("page reconnect id={id}")));
        self.stuck_asks = self.stuck_asks.saturating_add(1);
        out.extend(self.softphone_down(now, "page-asked"));
        (Some(id), out)
    }

    /// Any bridge sentinel from `label`: its page's JavaScript is running.
    pub fn on_page_alive(&mut self, _now: Instant, label: &str) -> Vec<Action> {
        let mut out = Vec::new();
        let Some(cur) = self.cur.as_mut() else {
            return out;
        };
        if cur.label != label {
            return out;
        }
        cur.reset_strikes();
        cur.no_answer_since = None;
        cur.held_since = None;
        let cancel = match &self.rebuild {
            Some(rb) if matches!(rb.stage, Stage::Waiting { .. }) && rb.trigger != Trigger::PageAsked => {
                Some(rb.id)
            }
            _ => None,
        };
        if let Some(id) = cancel {
            self.rebuild = None;
            out.push(log_action(format!("page alive: rebuild canceled id={id}")));
        }
        out
    }

    /// PHONE_STATE from `label` (available | call | offline | connecting; the
    /// voice page's shellPhoneState). `available` and `call` mean the
    /// softphone works: a pending restart is canceled. `offline` is either a
    /// break or Connect's own state with the softphone up, or a page that gave
    /// up (voice page halt(): stuck), so it is noted and asks for a probe,
    /// whose `a` field (the agent is up) tells them apart. A person who chose
    /// not to take calls is never treated as stuck.
    pub fn on_phone_state(&mut self, now: Instant, label: &str, state: &str) -> Vec<Action> {
        let mut out = Vec::new();
        let gen = match &self.cur {
            Some(c) if c.label == label => c.gen,
            _ => return out,
        };
        match state {
            "available" | "call" => {
                if let Some(cur) = self.cur.as_mut() {
                    cur.agent_seen = true;
                }
                self.reset_stuck();
                self.run_agent_seen = true;
                out.extend(self.restart_ready(state, now));
            }
            "offline" if self.restart.is_some() => {
                if let Some(r) = self.restart.as_mut() {
                    if !r.offline_at.is_some_and(|(g, _)| g == gen) {
                        r.offline_at = Some((gen, now));
                    }
                }
                if let Some(cur) = self.cur.as_mut() {
                    if cur.probe.is_none() && cur.next_probe_at > now {
                        cur.next_probe_at = now;
                    }
                }
                out.push(log_action(
                    "phone state offline: checking whether the softphone is up".to_string(),
                ));
            }
            _ => {}
        }
        out
    }

    /// The queued open step of rebuild `id` may still run.
    pub fn open_step_allowed(&self, id: u64) -> bool {
        matches!(&self.rebuild, Some(rb) if rb.id == id && matches!(rb.stage, Stage::Closing { .. }))
    }

    pub fn cancel_rebuild(&mut self, id: u64, why: &str) -> Vec<Action> {
        if self.rebuild.as_ref().is_some_and(|rb| rb.id == id) {
            self.rebuild = None;
            vec![log_action(format!("rebuild canceled reason={why} id={id}"))]
        } else {
            Vec::new()
        }
    }

    /// The open step of rebuild `id` ran without creating the always-on tab
    /// itself (it adopted a tab opened meanwhile, opened an unpinned one, or
    /// opened none): the ticket ends now, not after OPEN_LOST.
    pub fn finish_rebuild(&mut self, id: u64, how: &str) -> Vec<Action> {
        if self.rebuild.as_ref().is_some_and(|rb| rb.id == id) {
            self.rebuild = None;
            vec![log_action(format!("rebuild done how={how} id={id}"))]
        } else {
            Vec::new()
        }
    }
}

// ─── Tests ───────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    const COMPANY: &str = "3fa85f64-5717-4562-b3fc-2c963f66afa6";
    const OWNER: &str = "3fa85f64-5717-4562-b3fc-2c963f66afa6/9b2e8c1a-0d4f-4e6a-8b7c-1f2e3d4c5b6a";
    const OTHER: &str = "11111111-2222-3333-4444-555555555555/66666666-7777-8888-9999-aaaaaaaaaaaa";

    fn secs(t0: Instant, s: u64) -> Instant {
        t0 + Duration::from_secs(s)
    }

    fn page(k: &str, next: bool, ready: &str, status: Option<u16>) -> serde_json::Value {
        serde_json::json!({
            "k": k, "n": next, "c": false, "q": false, "a": false, "r": ready,
            "s": status, "t": 5, "o": true, "p": format!("/manage/{COMPANY}/voice"),
        })
    }

    fn set(mut v: serde_json::Value, key: &str, val: serde_json::Value) -> String {
        v[key] = val;
        v.to_string()
    }

    fn alive() -> String {
        page("p", true, "complete", Some(200)).to_string()
    }

    fn alb502() -> String {
        page("p", false, "complete", Some(502)).to_string()
    }

    fn blank() -> String {
        page("b", false, "complete", None).to_string()
    }

    fn error_page() -> String {
        page("e", false, "complete", None).to_string()
    }

    fn snap(owner: Option<&str>, phone: Option<&str>, pinned: bool, call: bool) -> Snapshot {
        Snapshot {
            exiting: false,
            owner: owner.map(str::to_string),
            phone: phone.map(str::to_string),
            phone_pinned: pinned,
            phone_has_webview: phone.is_some(),
            call_active: call,
        }
    }

    fn nav_start(id: u64, at: Instant) -> NavStart {
        NavStart {
            id,
            at,
            sentinel: false,
            target: "platform:/manage/:id/voice".to_string(),
            redirected: false,
        }
    }

    fn nav_done(id: u64, at: Instant, ok: bool, err: i32, http: Option<i32>) -> NavDone {
        NavDone {
            id,
            at,
            ok,
            err,
            http,
            source: Some(PageKind::Platform),
        }
    }

    /// The pinned Phone web view "tab-1" (gen 1), created at t0, its load
    /// events hooked.
    fn watched(t0: Instant) -> Watch {
        let mut w = Watch::new();
        let _ = w.on_webview_created(t0, "tab-1", 1, true);
        let _ = w.on_hooks(1, true);
        w
    }

    /// The same, with its first load arrived (navigation 1, OK at 1 s).
    fn loaded(t0: Instant) -> Watch {
        let mut w = watched(t0);
        let _ = w.on_nav_starting(1, nav_start(1, t0));
        let _ = w.on_nav_completed(secs(t0, 1), 1, nav_done(1, secs(t0, 1), true, 0, Some(200)));
        w
    }

    fn inject_probe(w: &mut Watch, now: Instant) -> (u64, u64) {
        w.seq += 1;
        let id = w.seq;
        let cur = w.cur.as_mut().expect("a Phone web view");
        cur.probe = Some((id, now));
        (cur.gen, id)
    }

    /// Answer a probe at `now` (one is put in flight first).
    fn answer(w: &mut Watch, now: Instant, json: &str, call: bool) -> Vec<Action> {
        let (gen, id) = inject_probe(w, now);
        w.on_probe_answer(now, gen, id, ProbeOutcome::Json(json.to_string()), call)
    }

    fn logs(a: &[Action]) -> Vec<String> {
        a.iter()
            .filter_map(|x| match x {
                Action::Log(m) => Some(m.clone()),
                _ => None,
            })
            .collect()
    }

    fn has_log(a: &[Action], needle: &str) -> bool {
        logs(a).iter().any(|m| m.contains(needle))
    }

    fn rebuilds(a: &[Action]) -> usize {
        a.iter()
            .filter(|x| matches!(x, Action::RunRebuild { .. }))
            .count()
    }

    fn clears(a: &[Action]) -> bool {
        a.iter().any(|x| matches!(x, Action::ClearStaleCall))
    }

    fn tries_restart(a: &[Action]) -> bool {
        a.iter().any(|x| matches!(x, Action::TryRestart))
    }

    /// The restart holds the rules asked the shell to log.
    fn holds(a: &[Action]) -> Vec<String> {
        a.iter()
            .filter_map(|x| match x {
                Action::RestartHeld { word, .. } => Some(word.clone()),
                _ => None,
            })
            .collect()
    }

    fn probes(a: &[Action]) -> Vec<(u64, u64)> {
        a.iter()
            .filter_map(|x| match x {
                Action::Probe { gen, id, .. } => Some((*gen, *id)),
                _ => None,
            })
            .collect()
    }

    fn test_rebuild(id: u64, trigger: Trigger, stage: Stage) -> Rebuild {
        Rebuild {
            id,
            trigger,
            stage,
            expedited: false,
        }
    }

    /// Drives the machine tick by tick; a probe is answered at once with
    /// `page` (None: never answered).
    struct Sim {
        w: Watch,
        t0: Instant,
        owner: Option<String>,
        label: String,
        pinned: bool,
        has_tab: bool,
        call: bool,
        page: Option<String>,
    }

    impl Sim {
        fn new(t0: Instant, w: Watch) -> Sim {
            Sim {
                w,
                t0,
                owner: Some(OWNER.to_string()),
                label: "tab-1".to_string(),
                pinned: true,
                has_tab: true,
                call: false,
                page: Some(alive()),
            }
        }

        fn snapshot(&self) -> Snapshot {
            Snapshot {
                exiting: false,
                owner: self.owner.clone(),
                phone: if self.has_tab { Some(self.label.clone()) } else { None },
                phone_pinned: self.pinned,
                phone_has_webview: self.has_tab,
                call_active: self.call,
            }
        }

        fn tick(&mut self, s: u64) -> Vec<Action> {
            let now = secs(self.t0, s);
            let snapshot = self.snapshot();
            let mut out = self.w.on_tick(now, &snapshot);
            for (gen, id) in probes(&out) {
                if let Some(json) = self.page.clone() {
                    let more = self
                        .w
                        .on_probe_answer(now, gen, id, ProbeOutcome::Json(json), self.call);
                    out.extend(more);
                }
            }
            out
        }

        fn run(&mut self, from: u64, to: u64) -> Vec<Action> {
            let mut all = Vec::new();
            let mut s = from;
            while s <= to {
                all.extend(self.tick(s));
                s += 5;
            }
            all
        }
    }

    // ── Pure functions ─────────────────────────────────────────────

    #[test]
    fn path_template_vectors() {
        let uuid = "3fa85f64-5717-4562-b3fc-2c963f66afa6";
        assert_eq!(path_template(&format!("/manage/{uuid}/voice")), "/manage/:id/voice");
        assert_eq!(
            path_template("/manage/3FA85F64-5717-4562-B3FC-2C963F66AFA6/voice/"),
            "/manage/:id/voice"
        );
        assert_eq!(
            path_template(&format!("/manage/{uuid}/clients/{uuid}")),
            "/manage/:id/clients/:id"
        );
        assert_eq!(path_template(&format!("/manage/{uuid}/login")), "/manage/:id/login");
        assert_eq!(path_template("/orders/12345"), "/orders/:n");
        assert_eq!(path_template("/page2"), "/page:n");
        assert_eq!(path_template("/a/jane.doe@example.com"), "/a/:x");
        assert_eq!(path_template("/t/abcdef0123456789abcd"), "/t/:x");
        assert_eq!(path_template("/x/%E2%9C%93"), "/x/:x");
        assert_eq!(path_template(""), "/");
        assert_eq!(path_template("/"), "/");
        assert_eq!(path_template("/voice?companyId=abc"), "/voice");
        assert_eq!(path_template("/a/b/c/d/e/f/g/h/i/j"), "/a/b/c/d/e/f/g/h/...");
        assert_eq!(path_template("/voice-settings"), "/voice-settings");
        assert_eq!(path_template("/voice/signin-complete"), "/voice/signin-complete");
    }

    #[test]
    fn url_kind_vectors() {
        assert_eq!(url_kind("about:blank"), PageKind::Blank);
        assert_eq!(url_kind(""), PageKind::Blank);
        assert_eq!(url_kind("https://platform.vistainterface.com/x"), PageKind::Platform);
        assert_eq!(url_kind("https://PLATFORM.vistainterface.com/x"), PageKind::Platform);
        assert_eq!(url_kind("https://app.vistainterface.com/login"), PageKind::Vista);
        assert_eq!(url_kind("https://vistainterface.com/"), PageKind::Vista);
        assert_eq!(url_kind("https://evilvistainterface.com/"), PageKind::Other);
        assert_eq!(url_kind("https://platform.vistainterface.com.evil.com/"), PageKind::Other);
        assert_eq!(url_kind("https://accounts.google.com/"), PageKind::Other);
        assert_eq!(url_kind("chrome-error://chromewebdata/"), PageKind::Error);
        assert_eq!(url_kind("http://platform.vistainterface.com/"), PageKind::Error);
        assert_eq!(url_kind("not a url"), PageKind::Error);
    }

    #[test]
    fn sentinels_recognised() {
        for s in [
            "https://vista-desktop.invalid/__close__",
            "https://vista-desktop.invalid/__call_active__/1",
            "https://vista-desktop.invalid/__agent_ready__",
            "https://vista-desktop.invalid/__reconnect_phone__",
            "https://vista-desktop.invalid/__phone_always_on__/a/b",
            "https://vista-desktop.invalid/__phone_signed_out__",
            "https://vista-desktop.invalid/__phone_state__/available",
            "https://vista-desktop.invalid/__call_ringing__/x",
            "https://vista-desktop.invalid/__call_ring_over__/x",
            "https://vista-desktop.invalid/__call_muted__/1",
            "https://vista-desktop.invalid/__restart_app__/t",
        ] {
            assert!(is_sentinel(s), "{s}");
        }
        assert!(!is_sentinel("https://platform.vistainterface.com/"));
    }

    #[test]
    fn log_target_never_leaks() {
        let url = format!(
            "https://platform.vistainterface.com/manage/{COMPANY}/clients/9b2e8c1a-0d4f-4e6a-8b7c-1f2e3d4c5b6a?phone=5715550142&name=Jane"
        );
        let t = log_target(&url);
        assert_eq!(t, "platform:/manage/:id/clients/:id");
        assert!(!t.contains('?') && !t.contains('=') && !t.contains("Jane"));
        let chars: Vec<char> = t.chars().collect();
        assert!(!chars.windows(4).any(|w| w.iter().all(|c| c.is_ascii_digit())));
        assert_eq!(log_target("https://accounts.google.com/o/oauth2/auth?client_id=123"), "other");
        assert_eq!(log_target("about:blank"), "blank");
        assert_eq!(log_target("chrome-error://chromewebdata/"), "error");
        assert_eq!(log_target("https://app.vistainterface.com/login?next=%2Fmanage"), "vista:/login");
        assert_eq!(log_target("https://platform.vistainterface.com"), "platform:/");
    }

    #[test]
    fn classify_nav_table() {
        let plat = Some(PageKind::Platform);
        assert_eq!(classify_nav(true, 0, Some(200), plat), NavClass::Ok);
        assert_eq!(classify_nav(false, 0, Some(502), plat), NavClass::Server(502));
        assert_eq!(classify_nav(true, 0, Some(503), None), NavClass::Server(503));
        assert_eq!(classify_nav(false, 12, Some(0), None), NavClass::Network);
        assert_eq!(classify_nav(false, 11, None, None), NavClass::Network);
        assert_eq!(classify_nav(false, 13, Some(0), None), NavClass::Network);
        assert_eq!(classify_nav(false, 12, Some(200), None), NavClass::Other);
        assert_eq!(classify_nav(false, 14, Some(0), plat), NavClass::Canceled);
        assert_eq!(classify_nav(false, 9, Some(0), None), NavClass::Canceled);
        assert_eq!(classify_nav(false, 9, Some(200), None), NavClass::Canceled);
        assert_eq!(
            classify_nav(false, 14, Some(0), Some(PageKind::Blank)),
            NavClass::BlankAfterFailure
        );
        assert_eq!(classify_nav(false, 2, Some(0), None), NavClass::Other);
        assert_eq!(classify_nav(false, 0, Some(404), None), NavClass::Other);
        for c in [NavClass::Server(500), NavClass::Network, NavClass::BlankAfterFailure] {
            assert!(c.strong(), "{c:?}");
        }
        for c in [NavClass::Ok, NavClass::Canceled, NavClass::Other] {
            assert!(!c.strong(), "{c:?}");
        }
    }

    #[test]
    fn web_error_and_process_names() {
        assert_eq!(web_error_name(0), "UNKNOWN");
        assert_eq!(web_error_name(9), "CONNECTION_ABORTED");
        assert_eq!(web_error_name(11), "DISCONNECTED");
        assert_eq!(web_error_name(14), "OPERATION_CANCELED");
        assert_eq!(web_error_name(18), "VALID_PROXY_AUTHENTICATION_REQUIRED");
        assert_eq!(web_error_name(99), "OTHER");
        assert_eq!(process_kind_name(0), "BROWSER_PROCESS_EXITED");
        assert_eq!(process_kind_name(1), "RENDER_PROCESS_EXITED");
        assert_eq!(process_kind_name(42), "OTHER");
    }

    #[test]
    fn parse_probe_cases() {
        let full = parse_probe(&alive()).expect("parses");
        assert_eq!(full.kind, PageKind::Platform);
        assert!(full.next && !full.hook && !full.streams && !full.agent);
        assert_eq!(full.ready, Ready::Complete);
        assert_eq!(full.status, Some(200));
        assert_eq!(full.resources, Some(5));
        assert_eq!(full.online, Some(true));
        assert_eq!(full.path_tpl, "/manage/:id/voice");
        let bare = parse_probe("{\"k\":\"b\"}").expect("defaults");
        assert!(!bare.next && !bare.agent);
        assert_eq!(bare.status, None);
        assert_eq!(bare.online, None);
        assert_eq!(bare.resources, None);
        assert_eq!(bare.ready, Ready::Unknown);
        assert_eq!(bare.path_tpl, "");
        assert!(parse_probe("{\"k\":\"x\"}").is_none());
        assert!(parse_probe("null").is_none());
        assert!(parse_probe("garbage").is_none());
        assert_eq!(parse_probe("{\"k\":\"p\",\"s\":0}").map(|r| r.status), Some(None));
        assert_eq!(
            parse_probe("{\"k\":\"p\",\"r\":\"weird\"}").map(|r| r.ready),
            Some(Ready::Unknown)
        );
    }

    #[test]
    fn probe_script_is_safe() {
        assert!(!PROBE_JS.contains('\\'));
        assert!(!PROBE_JS.contains('"'));
        for field in ["k:k", "n:n", "c:c", "q:q", "a:a", "s:s", "t:t", "o:o"] {
            assert!(PROBE_JS.contains(field), "{field}");
        }
        assert!(PROBE_JS.contains("__VISTA_ANSWER_CALL"));
        assert!(PROBE_JS.contains("agent.initialized===true"));
        assert!(!PROBE_JS.contains("_next/static"), "a chunk tag is no proof of life");
        assert!(
            PROBE_JS.contains(&format!("h==='{PLATFORM_HOST}'")),
            "the probe's host is the shell's Platform host"
        );
    }

    #[test]
    fn judge_probe_table() {
        let d = |s: u64| Duration::from_secs(s);
        let r = |j: String| parse_probe(&j).expect("parses");
        let next500 = page("p", true, "complete", Some(500)).to_string();
        assert_eq!(judge_probe(&r(alive()), d(25), None, false), Verdict::Alive);
        assert_eq!(
            judge_probe(&r(next500.clone()), d(25), None, false),
            Verdict::Dead(DeadReason::ServerError(500))
        );
        assert_eq!(
            judge_probe(&r(page("v", true, "complete", Some(200)).to_string()), d(25), None, false),
            Verdict::Alive
        );
        assert_eq!(
            judge_probe(&r(page("o", false, "complete", None).to_string()), d(25), None, false),
            Verdict::Alive
        );
        assert_eq!(judge_probe(&r(blank()), d(25), None, false), Verdict::Dead(DeadReason::Blank));
        assert_eq!(judge_probe(&r(blank()), d(30), None, true), Verdict::Loading);
        assert_eq!(judge_probe(&r(blank()), d(80), None, true), Verdict::Dead(DeadReason::Blank));
        assert_eq!(
            judge_probe(&r(error_page()), d(25), None, false),
            Verdict::Dead(DeadReason::ErrorPage)
        );
        assert_eq!(
            judge_probe(&r(alb502()), d(25), None, false),
            Verdict::Dead(DeadReason::NoApp(Some(502)))
        );
        let interactive = page("p", false, "interactive", None).to_string();
        assert_eq!(judge_probe(&r(interactive.clone()), d(30), None, false), Verdict::Loading);
        assert_eq!(
            judge_probe(&r(interactive.clone()), d(50), None, false),
            Verdict::Dead(DeadReason::StillLoading)
        );
        assert_eq!(
            judge_probe(&r(interactive), d(60), Some(d(30)), false),
            Verdict::Loading,
            "the load clock starts at ContentLoading"
        );
        assert_eq!(judge_probe(&r(alb502()), d(15), None, false), Verdict::Loading);
        assert_eq!(judge_probe(&r(next500), d(30), None, true), Verdict::Loading);
    }

    #[test]
    fn any_app_marker_means_alive() {
        let d = Duration::from_secs(60);
        let mut r = parse_probe(&alb502()).expect("parses");
        assert_eq!(judge_probe(&r, d, None, false), Verdict::Dead(DeadReason::NoApp(Some(502))));
        r.hook = true;
        assert_eq!(judge_probe(&r, d, None, false), Verdict::Alive, "the voice page's hook");
        r.hook = false;
        r.streams = true;
        assert_eq!(judge_probe(&r, d, None, false), Verdict::Alive, "Streams is loaded");
        r.streams = false;
        r.status = Some(200);
        r.next = true;
        assert_eq!(judge_probe(&r, d, None, false), Verdict::Alive, "Next on any path");
    }

    #[test]
    fn unambiguous_and_evidence_table() {
        assert!(unambiguous(Trigger::Dead(DeadReason::Blank)));
        assert!(unambiguous(Trigger::Dead(DeadReason::ErrorPage)));
        assert!(unambiguous(Trigger::Dead(DeadReason::NoApp(Some(502)))));
        assert!(unambiguous(Trigger::Dead(DeadReason::NeverLoaded)));
        assert!(unambiguous(Trigger::Dead(DeadReason::Silent(NavClass::Network))));
        assert!(!unambiguous(Trigger::Dead(DeadReason::NoApp(Some(200)))));
        assert!(!unambiguous(Trigger::Dead(DeadReason::NoApp(None))));
        assert!(!unambiguous(Trigger::Dead(DeadReason::StillLoading)));
        assert!(unambiguous(Trigger::RendererGone(1)));
        assert!(!unambiguous(Trigger::Unresponsive));
        assert_eq!(
            restart_evidence(Trigger::Dead(DeadReason::Blank), Some(NavClass::Canceled), Some(true)),
            Evidence::Engine
        );
        assert_eq!(
            restart_evidence(Trigger::Dead(DeadReason::Blank), Some(NavClass::Network), Some(true)),
            Evidence::Network
        );
        assert_eq!(
            restart_evidence(Trigger::Dead(DeadReason::NoApp(Some(502))), None, None),
            Evidence::Server
        );
        assert_eq!(
            restart_evidence(Trigger::Dead(DeadReason::NoApp(Some(200))), None, None),
            Evidence::Unclear
        );
        assert_eq!(
            restart_evidence(Trigger::RendererGone(1), Some(NavClass::Ok), None),
            Evidence::Engine
        );
        assert_eq!(
            restart_evidence(Trigger::Dead(DeadReason::NeverLoaded), None, Some(false)),
            Evidence::Network
        );
        let up = Some(true);
        for (t, want) in [
            (Trigger::Dead(DeadReason::ServerError(500)), Evidence::Server),
            (Trigger::Dead(DeadReason::ErrorPage), Evidence::Network),
            (Trigger::Dead(DeadReason::Silent(NavClass::Server(502))), Evidence::Server),
            (Trigger::Dead(DeadReason::Silent(NavClass::BlankAfterFailure)), Evidence::Engine),
            (Trigger::Dead(DeadReason::Silent(NavClass::Network)), Evidence::Network),
            (Trigger::Dead(DeadReason::NeverLoaded), Evidence::Engine),
            (Trigger::Dead(DeadReason::StillLoading), Evidence::Unclear),
            (Trigger::Dead(DeadReason::NavStalled), Evidence::Unclear),
            (Trigger::Dead(DeadReason::NoApp(None)), Evidence::Unclear),
            (Trigger::Missing, Evidence::Unclear),
            (Trigger::Unresponsive, Evidence::Unclear),
        ] {
            assert_eq!(restart_evidence(t, None, up), want, "{t:?}");
        }
        assert!(!unambiguous(Trigger::Dead(DeadReason::NavStalled)));
        assert!(unambiguous(Trigger::Missing));
        assert!(!unambiguous(Trigger::PageAsked));
        assert_eq!(hold_max(Trigger::Dead(DeadReason::NoApp(Some(200)))), Some(HOLD_MAX_NO_APP));
        assert_eq!(hold_max(Trigger::Dead(DeadReason::StillLoading)), Some(HOLD_MAX_NO_APP));
        assert_eq!(hold_max(Trigger::Dead(DeadReason::NavStalled)), Some(HOLD_MAX_STALLED));
        assert_eq!(hold_max(Trigger::Unresponsive), None);
        assert!(!Trigger::PageAsked.arms_restart());
        assert!(!Trigger::Unresponsive.arms_restart());
        assert!(!Trigger::Missing.arms_restart());
        assert!(Trigger::Dead(DeadReason::Blank).arms_restart());
    }

    #[test]
    fn backoff_schedule_and_stable_reset() {
        let delays: Vec<u64> = (0..7).map(|a| backoff_delay(a).as_secs()).collect();
        assert_eq!(delays, vec![10, 30, 60, 120, 300, 300, 300]);
        assert_eq!(backoff_delay(50).as_secs(), 300);
        let t0 = Instant::now();
        let mut w = loaded(t0);
        w.attempts = 3;
        let _ = w.on_alive(secs(t0, 100));
        let _ = w.on_alive(secs(t0, 220));
        assert_eq!(w.attempts, 3, "2 minutes alive does not reset the backoff");
        let a = w.on_alive(secs(t0, 400));
        assert_eq!(w.attempts, 0);
        assert!(has_log(&a, "backoff reset"));
    }

    #[test]
    fn voice_url_for_owner_cases() {
        assert_eq!(
            voice_url_for_owner(OWNER).as_deref(),
            Some("https://platform.vistainterface.com/manage/3fa85f64-5717-4562-b3fc-2c963f66afa6/voice")
        );
        assert_eq!(voice_url_for_owner("bad/x"), None);
        assert_eq!(voice_url_for_owner(""), None);
        assert_eq!(voice_url_for_owner(COMPANY), None);
    }

    #[test]
    fn utc_stamp_vectors() {
        assert_eq!(utc_stamp(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(utc_stamp(951_782_400_000), "2000-02-29T00:00:00.000Z");
        assert_eq!(utc_stamp(1_700_000_000_000), "2023-11-14T22:13:20.000Z");
        assert_eq!(utc_stamp(1_763_932_015_123), "2025-11-23T21:06:55.123Z");
        assert_eq!(utc_stamp(4_102_444_800_000), "2100-01-01T00:00:00.000Z");
    }

    #[test]
    fn idle_ms_handles_the_49_day_wrap() {
        assert_eq!(idle_ms(5, u32::MAX - 5), 11);
        assert_eq!(idle_ms(1_000, 400), 600);
        assert_eq!(idle_ms(400, 400), 0);
    }

    // ── Payment screens (v0.3.4) ───────────────────────────────────

    #[test]
    fn payment_screens_are_matched_by_whole_segment() {
        let appt = "9b2e8c1a-0d4f-4e6a-8b7c-1f2e3d4c5b6a";
        let screens = [
            format!("/manage/{COMPANY}/pos"),
            format!("/manage/{COMPANY}/checkout/{appt}"),
            "/manage/x/pos".to_string(),
            "/manage/x/pos/".to_string(),
            "/manage/x/pos/anything/below".to_string(),
            "/manage/x/checkout".to_string(),
            "/manage/x/checkout/".to_string(),
            "/manage/x/checkout/y/receipt".to_string(),
            "/manage/x/pos?saleId=1&from=invoices".to_string(),
            "/manage/x/checkout/y#tip".to_string(),
            "/manage/x/pos/?a=b#c".to_string(),
        ];
        for path in &screens {
            assert!(is_payment_path(path), "{path}");
        }
        let lookalikes = [
            "/manage/x/position",
            "/manage/x/pos-reports",
            "/manage/x/checkouts",
            "/manage/pos",
            "/manage/checkout",
            "/manage/pos/x",
            "/manage//pos",
            "/manage/x/possible",
            "/manage/x/repos",
            "/manage/x/precheckout",
            "/manage/x/checkout-settings",
            "/manage/x/reports/pos",
            "/manage/x/settings/checkout",
            "/manage/x/voice",
            "/manage/x",
            "/manage",
            "/pos",
            "/checkout/y",
            "/admin/x/pos",
            "/managex/y/pos",
            "/x/manage/y/pos",
            "/manage/x/p?pos",
            "/manage/x?/pos",
            "/manage/x#/pos",
            "/manage/x/?next=/manage/x/pos",
            "",
            "/",
        ];
        for path in lookalikes {
            assert!(!is_payment_path(path), "{path}");
        }
    }

    #[test]
    fn a_payment_screen_is_cleared_only_by_its_own_fresh_true() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let pos = ("tab-1".to_string(), "https://x/manage/a/pos".to_string());
        let co = ("tab-2".to_string(), "https://x/manage/a/checkout/b".to_string());
        let mut c = CardIdle::new();
        // Never asked: holds.
        assert!(!c.clear(t0, &pos.0, &pos.1));

        let round = c.ask(t0, vec![pos.clone(), co.clone()]);
        assert!(!c.clear(t0, &pos.0, &pos.1), "asked is not answered");
        assert!(!c.answer(round, "tab-1", Some("true")), "one still to come");
        assert!(c.clear(ms(100), &pos.0, &pos.1));
        assert!(!c.clear(ms(100), &co.0, &co.1), "the other screen still holds");
        assert!(c.answer(round, "tab-2", Some("true")), "the last one");
        assert!(c.clear(ms(100), &co.0, &co.1));
        assert!(c.asking());
        assert!(c.close(round));
        assert!(!c.asking());
        assert!(!c.close(round), "one decision per round");

        // It moved to another sale since, or is another tab: holds.
        assert!(!c.clear(ms(100), &pos.0, "https://x/manage/a/pos?saleId=1"));
        assert!(!c.clear(ms(100), "tab-9", &pos.1));
        // Old: holds, counted from the question.
        assert!(c.clear(t0 + CARD_IDLE_FRESH, &pos.0, &pos.1));
        assert!(!c.clear(t0 + CARD_IDLE_FRESH + Duration::from_millis(1), &pos.0, &pos.1));
        assert!(Duration::from_millis(CARD_IDLE_WAIT_MS) < CARD_IDLE_FRESH);
        // A new question voids the old answers, and late ones never count.
        let next = c.ask(ms(200), vec![pos.clone()]);
        assert!(!c.clear(ms(200), &pos.0, &pos.1));
        assert!(!c.answer(round, "tab-1", Some("true")));
        assert!(!c.clear(ms(200), &pos.0, &pos.1));
        assert!(!c.close(round));
        assert!(c.close(next), "the wait ran out");
        assert!(!c.answer(next, "tab-1", Some("true")), "after the decision");
        assert!(!c.clear(ms(300), &pos.0, &pos.1));
    }

    #[test]
    fn anything_but_a_plain_true_is_a_charge() {
        let t0 = Instant::now();
        for json in [
            None,
            Some("false"),
            Some("null"),
            Some(""),
            Some("\"true\""),
            Some("1"),
            Some("{}"),
            Some("truex"),
        ] {
            let mut c = CardIdle::new();
            let round = c.ask(t0, vec![("t".into(), "u".into())]);
            assert!(c.answer(round, "t", json), "{json:?}: still ends the wait");
            assert!(!c.clear(t0, "t", "u"), "{json:?}");
        }
        assert!(CARD_IDLE_JS.contains("===true"));
        assert!(CARD_IDLE_JS.contains(PLATFORM_HOST));
    }

    #[test]
    fn a_payment_screen_needs_an_hour_idle_and_only_postpones() {
        assert_eq!(RESTART_IDLE_MS, 600_000);
        assert_eq!(RESTART_IDLE_PAYMENT_MS, 3_600_000);
        assert_eq!(restart_idle_needed_ms(false), RESTART_IDLE_MS);
        assert_eq!(restart_idle_needed_ms(true), RESTART_IDLE_PAYMENT_MS);
        // The idle step of the restart's safety check.
        assert_eq!(idle_hold(None, false), Some("idle-unknown"));
        assert_eq!(idle_hold(None, true), Some("idle-unknown"));
        assert_eq!(idle_hold(Some(0), false), Some("active"));
        assert_eq!(idle_hold(Some(599_999), false), Some("active"));
        assert_eq!(idle_hold(Some(600_000), false), None);
        assert_eq!(idle_hold(Some(0), true), Some("payment-page"));
        assert_eq!(
            idle_hold(Some(600_000), true),
            Some("payment-page"),
            "10 minutes is not enough with a payment screen open"
        );
        assert_eq!(idle_hold(Some(3_599_999), true), Some("payment-page"));
        assert_eq!(idle_hold(Some(3_600_000), true), None);
        assert_eq!(idle_hold(Some(u32::MAX), true), None);
        // A payment screen never turns a hold into a restart.
        for ms in [0, 1, 599_999, 600_000, 600_001, 3_599_999, 3_600_000, u32::MAX] {
            let without = idle_hold(Some(ms), false);
            let with = idle_hold(Some(ms), true);
            assert!(without.is_none() || with.is_some(), "{ms}");
        }
        // Its hold line is throttled like every other one (once per reason
        // per 10 minutes; a different reason is written at once).
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = w.on_process_failed(secs(t0, 30), 1, 1, false);
        assert_eq!(w.restart_hold_due(secs(t0, 100), "payment-page"), Some(0));
        assert_eq!(w.restart_hold_due(secs(t0, 130), "payment-page"), None);
        assert_eq!(w.restart_hold_due(secs(t0, 160), "active"), Some(1));
        assert_eq!(w.restart_hold_due(secs(t0, 190), "payment-page"), Some(0));
        assert_eq!(w.restart_hold_due(secs(t0, 790), "payment-page"), Some(0));
    }

    #[test]
    fn a_restart_the_page_asks_for_holds_for_a_call_a_payment_screen_or_a_shutdown() {
        use std::cell::Cell;
        let payment_asked = Cell::new(0u32);
        let shutdown_asked = Cell::new(0u32);
        let check = |call: bool, payment: bool, shutdown: bool| {
            page_restart_hold(
                call,
                || {
                    payment_asked.set(payment_asked.get() + 1);
                    payment
                },
                || {
                    shutdown_asked.set(shutdown_asked.get() + 1);
                    shutdown
                },
            )
        };
        // A call or a ring holds first, and no web view is looked at.
        assert_eq!(check(true, false, false), Some("call"));
        assert_eq!(check(true, true, true), Some("call"));
        assert_eq!((payment_asked.get(), shutdown_asked.get()), (0, 0));
        // A payment screen anywhere in VISTA holds, however long it has been
        // open (there is no idle step: someone just pressed Reconnect).
        assert_eq!(check(false, true, false), Some("payment-page"));
        assert_eq!(check(false, true, true), Some("payment-page"));
        assert_eq!((payment_asked.get(), shutdown_asked.get()), (2, 0));
        // Then Windows shutting down.
        assert_eq!(check(false, false, true), Some("shutdown"));
        assert_eq!((payment_asked.get(), shutdown_asked.get()), (3, 1));
        // Nothing in the way: restart now.
        assert_eq!(check(false, false, false), None);
        assert_eq!((payment_asked.get(), shutdown_asked.get()), (4, 2));
        // Never looser than the automatic restart's test for the same moment
        // with nobody at the computer for an hour.
        for call in [false, true] {
            for payment in [false, true] {
                for shutdown in [false, true] {
                    let page = check(call, payment, shutdown);
                    let auto = safety_hold(call, Some(u32::MAX), || payment, || shutdown);
                    assert!(page.is_some() || auto.is_none(), "{call} {payment} {shutdown}");
                }
            }
        }
    }

    #[test]
    fn the_safety_test_keeps_its_order_and_asks_only_what_can_matter() {
        use std::cell::Cell;
        let payment_asked = Cell::new(0u32);
        let shutdown_asked = Cell::new(0u32);
        let check = |call: bool, idle: Option<u32>, payment: bool, shutdown: bool| {
            safety_hold(
                call,
                idle,
                || {
                    payment_asked.set(payment_asked.get() + 1);
                    payment
                },
                || {
                    shutdown_asked.set(shutdown_asked.get() + 1);
                    shutdown
                },
            )
        };
        let ten = RESTART_IDLE_MS;
        let hour = RESTART_IDLE_PAYMENT_MS;
        // A call or a ring holds first, whatever else is true, and nothing
        // else is asked: no web view is looked at during a call.
        assert_eq!(check(true, Some(u32::MAX), false, false), Some("call"));
        assert_eq!(check(true, None, true, true), Some("call"));
        assert_eq!((payment_asked.get(), shutdown_asked.get()), (0, 0));
        // Idle unknown counts as someone at the computer; nothing more asked.
        assert_eq!(check(false, None, true, true), Some("idle-unknown"));
        assert_eq!((payment_asked.get(), shutdown_asked.get()), (0, 0));
        // Then the idle step: the payment screens are asked under an hour idle.
        assert_eq!(check(false, Some(0), false, false), Some("active"));
        assert_eq!(check(false, Some(0), true, false), Some("payment-page"));
        assert_eq!(check(false, Some(ten - 1), false, true), Some("active"));
        assert_eq!(check(false, Some(ten), true, false), Some("payment-page"));
        assert_eq!(check(false, Some(hour - 1), true, true), Some("payment-page"));
        assert_eq!(payment_asked.get(), 5);
        assert_eq!(shutdown_asked.get(), 0, "shutdown is asked only once the rest passed");
        // An hour idle: the payment screens no longer matter, so they are not
        // looked at.
        assert_eq!(check(false, Some(hour), true, false), None);
        assert_eq!(check(false, Some(u32::MAX), true, false), None);
        assert_eq!(payment_asked.get(), 5);
        assert_eq!(shutdown_asked.get(), 2);
        // Then Windows shutting down.
        assert_eq!(check(false, Some(ten), false, true), Some("shutdown"));
        assert_eq!(check(false, Some(hour), true, true), Some("shutdown"));
        assert_eq!(check(false, Some(ten), false, false), None);
        assert_eq!(payment_asked.get(), 7);
        assert_eq!(shutdown_asked.get(), 5);
        // Between the call and the shutdown steps it is exactly idle_hold, so
        // a payment screen still only ever postpones.
        for ms in [0, 1, ten - 1, ten, ten + 1, hour - 1, hour, u32::MAX] {
            for payment in [false, true] {
                assert_eq!(
                    check(false, Some(ms), payment, false),
                    idle_hold(Some(ms), payment && ms < hour),
                    "{ms} {payment}"
                );
            }
            let without = check(false, Some(ms), false, false);
            let with = check(false, Some(ms), true, false);
            assert!(without.is_none() || with.is_some(), "{ms}");
        }
    }

    #[test]
    fn a_waiting_install_logs_its_holds_like_the_restart() {
        // At most once per reason per 10 minutes; a different reason at once,
        // with the count of the lines left out.
        let t0 = Instant::now();
        let mut h = HoldLog::new();
        assert_eq!(h.due(t0, "active"), Some(0));
        assert_eq!(h.due(secs(t0, 30), "active"), None);
        assert_eq!(h.due(secs(t0, 60), "active"), None);
        assert_eq!(h.due(secs(t0, 90), "payment-page"), Some(2));
        assert_eq!(h.due(secs(t0, 120), "payment-page"), None);
        assert_eq!(h.due(secs(t0, 689), "payment-page"), None);
        assert_eq!(h.due(secs(t0, 690), "payment-page"), Some(2));
        assert_eq!(h.due(secs(t0, 700), "payment-page"), None);
        let lines = vec![
            install_held_line("payment-page", 0, Some(754_321)),
            install_held_line("idle-unknown", 3, None),
            install_held_line("call", 0, Some(0)),
        ];
        assert_eq!(lines[0], "update install held reason=payment-page idle=754s");
        assert_eq!(
            lines[1],
            "update install held reason=idle-unknown idle=unknown repeats-suppressed=3"
        );
        assert_eq!(lines[2], "update install held reason=call idle=0s");
        assert_phi_safe(&lines);
        // Once it may go, it goes within one check: the checks are far more
        // frequent than the 10 idle minutes, and an answer never takes longer
        // than the gap between two checks.
        assert!(INSTALL_POLL <= INSTALL_ANSWER_TIMEOUT);
        assert!(INSTALL_ANSWER_TIMEOUT < INSTALL_CHECK_EVERY);
        assert!(INSTALL_CHECK_EVERY.as_millis() * 10 <= u128::from(RESTART_IDLE_MS));
    }

    #[test]
    fn restart_history_rules() {
        let hour = 3_600_000;
        let now = 10 * RESTART_WINDOW_MS;
        assert_eq!(restart_decision(&[], now), Ok(vec![now]));
        assert_eq!(
            restart_decision(&[now - 600_000], now),
            Err(RestartHold::Cooldown { since_last_s: 600 })
        );
        let three = [now - 5 * hour, now - 4 * hour, now - 3 * hour];
        assert_eq!(restart_decision(&three, now), Err(RestartHold::Cap { count: 3 }));
        let old = [now - RESTART_WINDOW_MS, now - 7 * hour];
        assert_eq!(restart_decision(&old, now), Ok(vec![now]));
        assert_eq!(
            restart_decision(&[now + hour], now),
            Err(RestartHold::Cooldown { since_last_s: 0 }),
            "a time in the future (clock moved back) counts as now"
        );
        let two = [now - 2 * hour, now - 5 * hour];
        assert_eq!(restart_decision(&two, now), Ok(vec![now - 5 * hour, now - 2 * hour, now]));
        assert_eq!(normalize_history(&[now + hour], now), (vec![now], true));
        assert_eq!(normalize_history(&[now - hour], now), (vec![now - hour], false));
    }

    #[test]
    fn history_file_reading() {
        let now = 5_000_000;
        assert_eq!(history_from_read(&HistoryRead::Missing, now), (Vec::new(), false));
        assert_eq!(
            history_from_read(&HistoryRead::Text("[1,2]".to_string()), now),
            (vec![1, 2], false)
        );
        assert_eq!(
            history_from_read(&HistoryRead::Text("garbage".to_string()), now),
            (vec![now], true)
        );
        assert_eq!(
            history_from_read(&HistoryRead::Text("[-1]".to_string()), now),
            (vec![now], true)
        );
        assert_eq!(history_from_read(&HistoryRead::Unreadable, now), (vec![now], true));
        assert_eq!(parse_history(&history_json(&[3, 4])), Some(vec![3, 4]));
        assert_eq!(parse_history("{\"a\":1}"), None);
    }

    #[test]
    fn handoff_round_trip() {
        let now = 1_763_932_015_123;
        let text = handoff_json(OWNER, now);
        let (company, user) = parse_handoff(&text, now + 30_000).expect("a fresh hand-off");
        assert_eq!(format!("{company}/{user}"), OWNER);
        assert!(parse_handoff(&text, now + HANDOFF_MAX_AGE_MS + 1).is_none(), "too old");
        assert!(parse_handoff(&text, now - 60_000).is_none(), "from the future");
        assert!(parse_handoff(&handoff_json("bad/x", now), now).is_none());
        assert!(parse_handoff("garbage", now).is_none());
    }

    // ── The state machine ──────────────────────────────────────────

    #[test]
    fn healthy_page_never_rebuilds() {
        let t0 = Instant::now();
        let mut sim = Sim::new(t0, watched(t0));
        let all = sim.run(5, 1800);
        assert_eq!(rebuilds(&all), 0);
        assert!(!clears(&all));
        assert!(!tries_restart(&all));
        assert_eq!(probes(&all).len(), 30, "one probe a minute from 20 s");
    }

    #[test]
    fn no_probe_inside_grace() {
        let t0 = Instant::now();
        let mut w = watched(t0);
        let _ = w.on_nav_starting(1, nav_start(7, t0));
        let mut sim = Sim::new(t0, w);
        for s in [5, 10, 15] {
            assert!(probes(&sim.tick(s)).is_empty(), "no probe at {s} s");
        }
        assert_eq!(probes(&sim.tick(20)).len(), 1);
    }

    #[test]
    fn two_strikes_ten_seconds_apart_needed() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let a1 = answer(&mut w, secs(t0, 20), &alb502(), false);
        assert!(!clears(&a1) && !has_log(&a1, "scheduled"));
        let a2 = answer(&mut w, secs(t0, 25), &alb502(), false);
        assert!(!clears(&a2) && !has_log(&a2, "scheduled"), "5 s later is not enough");
        let a3 = answer(&mut w, secs(t0, 31), &alb502(), false);
        assert!(clears(&a3));
        assert!(has_log(&a3, "rebuild #1 scheduled in=10s"));
        assert_eq!(rebuilds(&a3), 0);
        let s = snap(Some(OWNER), Some("tab-1"), true, false);
        assert_eq!(rebuilds(&w.on_tick(secs(t0, 41), &s)), 1);
    }

    #[test]
    fn failed_navigation_only_probes() {
        let cases = [
            (false, 12, Some(0), Some(PageKind::Platform)),
            (false, 0, Some(502), Some(PageKind::Platform)),
            (false, 14, Some(0), Some(PageKind::Platform)),
            (false, 14, Some(0), Some(PageKind::Blank)),
            (false, 2, Some(0), None),
        ];
        for (ok, err, http, source) in cases {
            let t0 = Instant::now();
            let mut w = loaded(t0);
            let _ = answer(&mut w, secs(t0, 20), &alive(), false);
            let _ = w.on_nav_starting(1, nav_start(2, secs(t0, 30)));
            // In flight at 50 s: still loading, next look at 60 s.
            let _ = answer(&mut w, secs(t0, 50), &blank(), false);
            let done = NavDone {
                id: 2,
                at: secs(t0, 52),
                ok,
                err,
                http,
                source,
            };
            let a = w.on_nav_completed(secs(t0, 52), 1, done);
            assert_eq!(rebuilds(&a), 0, "{err}");
            assert!(!clears(&a), "{err}");
            let next = w.cur.as_ref().map(|c| c.next_probe_at);
            assert_eq!(next, Some(secs(t0, 52)), "probe at once ({err})");
        }
    }

    #[test]
    fn stale_generation_ignored() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = w.on_webview_created(secs(t0, 5), "tab-2", 2, true);
        assert!(w
            .on_nav_completed(secs(t0, 6), 1, nav_done(9, secs(t0, 6), false, 11, None))
            .is_empty());
        assert!(w.on_process_failed(secs(t0, 6), 1, 1, false).is_empty());
        assert!(w
            .on_probe_answer(secs(t0, 30), 1, 1, ProbeOutcome::Json(blank()), false)
            .is_empty());
        let (gen, id) = inject_probe(&mut w, secs(t0, 30));
        assert!(w
            .on_probe_answer(secs(t0, 31), gen, id + 100, ProbeOutcome::Json(blank()), false)
            .is_empty());
        assert!(w.rebuild.is_none());
    }

    #[test]
    fn closed_webview_ignored() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let a = w.on_webview_closed("tab-1");
        assert!(has_log(&a, "webview close gen=1"));
        assert!(w.on_process_failed(secs(t0, 5), 1, 1, false).is_empty());
        assert!(w.on_webview_closed("tab-1").is_empty());
    }

    #[test]
    fn unresponsive_with_call_never_rebuilds() {
        let t0 = Instant::now();
        let mut sim = Sim::new(t0, loaded(t0));
        sim.call = true;
        sim.page = None;
        let all = sim.run(5, 1800);
        assert_eq!(rebuilds(&all), 0);
        assert!(!clears(&all));
        assert!(!has_log(&all, "scheduled"));
        assert!(has_log(&all, "no answer during a call: waiting"));
    }

    #[test]
    fn unresponsive_without_call_rebuilds_after_two_minutes() {
        let t0 = Instant::now();
        let mut sim = Sim::new(t0, loaded(t0));
        sim.page = None;
        let early = sim.run(5, 155);
        assert!(!has_log(&early, "scheduled"), "no verdict before 2 min of silence");
        let verdict = sim.run(160, 185);
        assert!(has_log(&verdict, "dead gen=1 reason=unresponsive"));
        assert!(has_log(&verdict, "rebuild #1 scheduled in=10s"));
        assert!(!clears(&verdict), "an unanswered page may still carry a call");
        assert!(!tries_restart(&verdict));
        assert!(sim.w.restart.is_none(), "an unanswered page never arms the restart");
        // A call starts before the rebuild fires: it is canceled.
        sim.call = true;
        let fire = sim.run(190, 200);
        assert!(has_log(&fire, "rebuild canceled reason=call"));
        assert_eq!(rebuilds(&fire), 0);
    }

    #[test]
    fn renderer_exit_is_immediate_and_definite() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let a = w.on_process_failed(secs(t0, 30), 1, 1, false);
        assert!(clears(&a));
        assert!(has_log(
            &a,
            "rebuild #1 scheduled in=10s trigger=renderer-gone:RENDER_PROCESS_EXITED"
        ));
        assert!(w.restart.is_some(), "a renderer exit arms the restart");
        assert!(!tries_restart(&a), "but not before a minute has passed");
        let b = w.on_process_failed(secs(t0, 31), 1, 3, false);
        assert_eq!(b.len(), 1);
        assert!(has_log(&b, "FRAME_RENDER_PROCESS_EXITED"));
    }

    #[test]
    fn browser_process_exit_waits_for_the_restart() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let a = w.on_process_failed(secs(t0, 30), 1, 0, false);
        assert!(clears(&a));
        assert!(has_log(&a, "rebuild skipped reason=browser-process-gone"));
        assert!(w.rebuild.is_none());
        assert!(w.restart.is_some());
    }

    #[test]
    fn one_rebuild_in_flight() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let first = w.on_process_failed(secs(t0, 30), 1, 1, false);
        assert_eq!(logs(&first).iter().filter(|m| m.contains("restart pending")).count(), 1);
        let again = w.on_process_failed(secs(t0, 31), 1, 1, false);
        assert!(!has_log(&again, "scheduled"));
        assert!(!has_log(&again, "restart pending"), "armed once");
        let (ticket, acts) = w.on_page_reconnect(secs(t0, 32));
        assert!(ticket.is_none());
        assert!(has_log(&acts, "page reconnect ignored: rebuild pending"));
    }

    #[test]
    fn page_reconnect_immediate_and_attempts_untouched() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        w.attempts = 2;
        let (ticket, _) = w.on_page_reconnect(secs(t0, 40));
        let id = ticket.expect("a rebuild ticket at once");
        assert!(w.open_step_allowed(id));
        assert_eq!(w.attempts, 2);
        assert!(w.restart.is_none(), "a page-asked rebuild never arms the restart");
    }

    #[test]
    fn page_reconnect_after_signout_finishes_the_signout() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = w.on_signed_out(secs(t0, 10));
        let (ticket, a) = w.on_page_reconnect(secs(t0, 20));
        assert!(ticket.is_none());
        assert!(a.iter().any(|x| matches!(x, Action::FinishSignOut)));
    }

    #[test]
    fn ensure_same_owner_skips_and_expedites_once() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        w.wanted = Some(OWNER.to_string());
        w.rebuild = Some(test_rebuild(
            9,
            Trigger::Dead(DeadReason::Blank),
            Stage::Waiting { at: secs(t0, 300) },
        ));
        let (go, _) = w.on_ensure(secs(t0, 10), OWNER, Some(OWNER));
        assert!(!go);
        assert_eq!(
            w.rebuild.as_ref().map(|r| r.stage),
            Some(Stage::Waiting { at: secs(t0, 10) })
        );
        let (go2, _) = w.on_ensure(secs(t0, 20), OWNER, Some(OWNER));
        assert!(!go2);
        assert_eq!(
            w.rebuild.as_ref().map(|r| r.stage),
            Some(Stage::Waiting { at: secs(t0, 10) }),
            "expedited once only"
        );
    }

    #[test]
    fn ensure_new_owner_cancels_and_proceeds() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        w.wanted = Some(OWNER.to_string());
        w.attempts = 3;
        w.rebuild = Some(test_rebuild(
            9,
            Trigger::Dead(DeadReason::Blank),
            Stage::Waiting { at: secs(t0, 300) },
        ));
        let (go, a) = w.on_ensure(secs(t0, 10), OTHER, Some(OWNER));
        assert!(go);
        assert!(w.rebuild.is_none());
        assert_eq!(w.attempts, 0);
        assert!(has_log(&a, "owner=changed"));
    }

    #[test]
    fn ensure_without_rebuild_probes_soon() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = answer(&mut w, secs(t0, 20), &alive(), false);
        let (go, _) = w.on_ensure(secs(t0, 40), OWNER, Some(OWNER));
        assert!(go);
        assert_eq!(w.cur.as_ref().map(|c| c.next_probe_at), Some(secs(t0, 40)));
    }

    #[test]
    fn signout_blocks_rebuild_and_recreate() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = w.on_signed_out(secs(t0, 10));
        let a = w.on_process_failed(secs(t0, 30), 1, 1, true);
        assert!(clears(&a), "the page is gone, so the call flag was stale");
        assert!(a.iter().any(|x| matches!(x, Action::FinishSignOut)));
        assert!(!has_log(&a, "scheduled"));
        assert!(w.restart.is_none());
        // No Phone tab while signed out (the call flag kept the owner): never re-created.
        let s = snap(Some(OWNER), None, false, false);
        let mut all = Vec::new();
        for k in 0..10 {
            all.extend(w.on_tick(secs(t0, 40 + 5 * k), &s));
        }
        assert!(!has_log(&all, "scheduled"));
        // The next sign-in re-arms the watchdog.
        let (go, _) = w.on_ensure(secs(t0, 100), OWNER, None);
        assert!(go);
        let mut after = Vec::new();
        for k in 0..4 {
            after.extend(w.on_tick(secs(t0, 105 + 5 * k), &s));
        }
        assert!(has_log(&after, "reason=missing"));
        assert!(has_log(&after, "scheduled"));
    }

    #[test]
    fn no_owner_is_idle() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        w.rebuild = Some(test_rebuild(3, Trigger::Missing, Stage::Waiting { at: secs(t0, 50) }));
        let _ = w.on_process_failed(secs(t0, 20), 1, 1, false);
        assert!(w.restart.is_some());
        let a = w.on_tick(secs(t0, 60), &snap(None, Some("tab-1"), true, false));
        assert!(w.rebuild.is_none());
        assert!(w.restart.is_none());
        assert_eq!(rebuilds(&a), 0);
        assert!(probes(&a).is_empty());
        assert!(has_log(&a, "stop reason=no-owner"));
        assert!(has_log(&a, "restart canceled reason=signed-out"));
    }

    #[test]
    fn missing_tab_recreated_after_confirm() {
        let t0 = Instant::now();
        let mut sim = Sim::new(t0, loaded(t0));
        sim.has_tab = false;
        let early = sim.run(5, 10);
        assert!(!has_log(&early, "scheduled"));
        let at15 = sim.tick(15);
        assert!(has_log(&at15, "rebuild #1 scheduled in=10s trigger=missing"));
        assert!(sim.w.restart.is_none(), "a missing tab never arms the restart");
        let created = sim.w.on_webview_created(secs(t0, 20), "tab-2", 2, true);
        assert!(has_log(&created, "rebuild superseded"));
        assert!(sim.w.rebuild.is_none());
    }

    #[test]
    fn stuck_logged_once_after_three() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        w.attempts = 3;
        let a = w.schedule_rebuild(secs(t0, 10), Trigger::Dead(DeadReason::Blank));
        assert!(has_log(&a, "engine may be stuck"));
        assert!(has_log(&a, "rebuild #4 scheduled in=120s"));
        w.rebuild = None;
        w.attempts = 4;
        let b = w.schedule_rebuild(secs(t0, 20), Trigger::Dead(DeadReason::Blank));
        assert!(!has_log(&b, "engine may be stuck"));
        assert!(has_log(&b, "in=300s"));
    }

    #[test]
    fn alive_during_wait_cancels() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        w.rebuild = Some(test_rebuild(
            4,
            Trigger::Dead(DeadReason::ErrorPage),
            Stage::Waiting { at: secs(t0, 90) },
        ));
        let a = answer(&mut w, secs(t0, 60), &alive(), false);
        assert!(w.rebuild.is_none());
        assert!(has_log(&a, "came back by itself"));
    }

    #[test]
    fn online_flip_expedites_once() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        w.rebuild = Some(test_rebuild(
            4,
            Trigger::Dead(DeadReason::ErrorPage),
            Stage::Waiting { at: secs(t0, 300) },
        ));
        w.last_online = Some(false);
        let a = answer(&mut w, secs(t0, 60), &error_page(), false);
        assert!(has_log(&a, "network back"));
        assert_eq!(
            w.rebuild.as_ref().map(|r| r.stage),
            Some(Stage::Waiting { at: secs(t0, 63) })
        );
        w.last_online = Some(false);
        let _ = answer(&mut w, secs(t0, 61), &error_page(), false);
        assert_eq!(
            w.rebuild.as_ref().map(|r| r.stage),
            Some(Stage::Waiting { at: secs(t0, 63) }),
            "once per step"
        );
        // A flip seen before the verdict makes the first wait 3 s.
        let mut v = loaded(t0);
        v.last_online = Some(false);
        let _ = answer(&mut v, secs(t0, 20), &error_page(), false);
        let b = answer(&mut v, secs(t0, 30), &error_page(), false);
        assert!(has_log(&b, "rebuild #1 scheduled in=3s"));
    }

    #[test]
    fn sentinel_navigation_ignored() {
        let t0 = Instant::now();
        let mut w = watched(t0);
        let _ = w.on_nav_starting(1, nav_start(5, t0));
        let mut s = nav_start(6, secs(t0, 30));
        s.sentinel = true;
        assert!(w.on_nav_starting(1, s).is_empty());
        let (started, in_flight) = {
            let c = w.cur.as_ref().expect("cur");
            (c.nav_started, c.nav_in_flight)
        };
        assert_eq!(started, t0);
        assert_eq!(in_flight, Some(5));
        let done = NavDone {
            id: 6,
            at: secs(t0, 30),
            ok: false,
            err: 14,
            http: Some(0),
            source: Some(PageKind::Platform),
        };
        assert!(w.on_nav_completed(secs(t0, 30), 1, done).is_empty());
        assert_eq!(w.cur.as_ref().map(|c| c.nav_in_flight), Some(Some(5)));
    }

    #[test]
    fn navigation_storm_does_not_hide_death() {
        let t0 = Instant::now();
        let mut w = watched(t0);
        for k in 0..10u64 {
            let _ = w.on_nav_starting(1, nav_start(k + 1, secs(t0, 10 * k)));
            let at = secs(t0, 10 * k + 1);
            let _ = w.on_nav_completed(at, 1, nav_done(k + 1, at, false, 11, None));
        }
        let a1 = answer(&mut w, secs(t0, 100), &error_page(), false);
        assert!(!has_log(&a1, "scheduled"));
        // Another reload: in a storm it renews neither the grace nor the strikes.
        let _ = w.on_nav_starting(1, nav_start(11, secs(t0, 105)));
        let _ = w.on_nav_completed(secs(t0, 106), 1, nav_done(11, secs(t0, 106), false, 11, None));
        let a2 = answer(&mut w, secs(t0, 110), &error_page(), false);
        assert!(has_log(&a2, "rebuild #1 scheduled"));
    }

    #[test]
    fn exiting_produces_nothing() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        w.rebuild = Some(test_rebuild(1, Trigger::Missing, Stage::Waiting { at: t0 }));
        let mut s = snap(Some(OWNER), Some("tab-1"), true, false);
        s.exiting = true;
        assert!(w.on_tick(secs(t0, 30), &s).is_empty());
    }

    #[test]
    fn open_step_ticket() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let (ticket, _) = w.on_page_reconnect(secs(t0, 30));
        let id = ticket.expect("ticket");
        assert!(w.open_step_allowed(id));
        assert!(!w.open_step_allowed(id + 1));
        let _ = w.on_signed_out(secs(t0, 31));
        assert!(!w.open_step_allowed(id));
        // A Closing stage that never opened is abandoned after 30 s.
        let mut w2 = loaded(t0);
        w2.rebuild = Some(test_rebuild(7, Trigger::Missing, Stage::Closing { since: secs(t0, 10) }));
        let s = snap(Some(OWNER), Some("tab-1"), true, false);
        assert!(probes(&w2.on_tick(secs(t0, 35), &s)).is_empty(), "no probes while closing");
        let lost = w2.on_tick(secs(t0, 40), &s);
        assert!(has_log(&lost, "rebuild lost id=7"));
        assert!(w2.rebuild.is_none());
    }

    #[test]
    fn page_alive_resets_strikes_and_cancels_wait() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = answer(&mut w, secs(t0, 20), &blank(), false);
        assert_eq!(w.cur.as_ref().map(|c| c.strikes), Some(1));
        w.rebuild = Some(test_rebuild(
            5,
            Trigger::Dead(DeadReason::Blank),
            Stage::Waiting { at: secs(t0, 60) },
        ));
        assert!(w.on_page_alive(secs(t0, 25), "tab-9").is_empty());
        assert!(w.rebuild.is_some());
        let a = w.on_page_alive(secs(t0, 25), "tab-1");
        assert!(has_log(&a, "page alive: rebuild canceled"));
        assert!(w.rebuild.is_none());
        assert_eq!(w.cur.as_ref().map(|c| c.strikes), Some(0));
    }

    #[test]
    fn initial_load_protected_without_nav_start() {
        let t0 = Instant::now();
        let mut w = watched(t0);
        let a = answer(&mut w, secs(t0, 25), &blank(), false);
        assert_eq!(w.cur.as_ref().map(|c| c.strikes), Some(0));
        assert!(has_log(&a, "verdict=loading"));
    }

    #[test]
    fn ambiguous_no_app_held_while_call_flagged() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let no_app = page("p", false, "complete", Some(200)).to_string();
        let _ = answer(&mut w, secs(t0, 20), &no_app, true);
        let a = answer(&mut w, secs(t0, 30), &no_app, true);
        assert!(has_log(&a, "held gen=1 reason=call-flag trigger=dead:no-app:200 max=180s"));
        assert!(!clears(&a));
        assert!(!has_log(&a, "scheduled"));
        assert!(w.restart.is_none());
        // The load balancer's 502 page is unambiguous: the stale flag goes.
        let mut w2 = loaded(t0);
        let _ = answer(&mut w2, secs(t0, 20), &alb502(), true);
        let b = answer(&mut w2, secs(t0, 30), &alb502(), true);
        assert!(clears(&b));
        assert!(has_log(&b, "scheduled"));
    }

    #[test]
    fn still_loading_needs_a_stall() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let loading = |t: u64| set(page("p", false, "interactive", Some(200)), "t", serde_json::json!(t));
        let _ = answer(&mut w, secs(t0, 50), &loading(5), false);
        let a = answer(&mut w, secs(t0, 60), &loading(9), false);
        assert!(!has_log(&a, "scheduled"), "it is still making progress");
        assert_eq!(w.cur.as_ref().map(|c| c.strikes), Some(0));
        let _ = answer(&mut w, secs(t0, 70), &loading(9), false);
        let b = answer(&mut w, secs(t0, 80), &loading(9), false);
        assert!(has_log(&b, "reason=dead:still-loading"));
    }

    #[test]
    fn late_answer_counts_as_alive() {
        let t0 = Instant::now();
        let mut sim = Sim::new(t0, loaded(t0));
        sim.page = None;
        let _ = sim.run(5, 40);
        let (gen, late_id, waiting) = {
            let c = sim.w.cur.as_ref().expect("cur");
            (c.gen, c.late_probe.expect("the timed-out probe is remembered"), c.no_answer_since.is_some())
        };
        assert!(waiting);
        let a = sim
            .w
            .on_probe_answer(secs(t0, 45), gen, late_id, ProbeOutcome::Json(alive()), false);
        assert!(has_log(&a, "probe late"));
        let c = sim.w.cur.as_ref().expect("cur");
        assert!(c.no_answer_since.is_none());
        assert!(c.late_probe.is_none());
        assert_eq!(c.next_probe_at, secs(t0, 105));
    }

    #[test]
    fn late_dead_answer_is_no_evidence() {
        let t0 = Instant::now();
        let mut sim = Sim::new(t0, loaded(t0));
        sim.page = None;
        let _ = sim.run(5, 40);
        let (gen, late_id) = {
            let c = sim.w.cur.as_ref().expect("cur");
            (c.gen, c.late_probe.expect("remembered"))
        };
        let _ = sim
            .w
            .on_probe_answer(secs(t0, 45), gen, late_id, ProbeOutcome::Json(blank()), false);
        let c = sim.w.cur.as_ref().expect("cur");
        assert_eq!(c.strikes, 0);
        assert!(c.no_answer_since.is_none());
    }

    #[test]
    fn error_page_that_stays_silent_is_definite() {
        let t0 = Instant::now();
        let mut w = watched(t0);
        let _ = w.on_nav_starting(1, nav_start(3, t0));
        let c = ContentEvt {
            id: 3,
            at: secs(t0, 1),
            error_page: true,
        };
        let _ = w.on_content_loading(secs(t0, 1), 1, c);
        let _ = w.on_nav_completed(secs(t0, 1), 1, nav_done(3, secs(t0, 1), false, 11, None));
        let mut sim = Sim::new(t0, w);
        sim.page = None;
        sim.call = true; // stale: the old document is gone
        let all = sim.run(5, 75);
        assert!(clears(&all));
        assert!(has_log(&all, "reason=dead:silent:network"));
        assert!(has_log(&all, "scheduled"));
        assert!(sim
            .w
            .restart
            .as_ref()
            .is_some_and(|r| r.evidence == Evidence::Network));
    }

    #[test]
    fn load_that_never_arrived_is_definite() {
        let t0 = Instant::now();
        let mut w = watched(t0);
        let _ = w.on_nav_starting(1, nav_start(1, t0));
        let mut sim = Sim::new(t0, w);
        sim.page = None;
        sim.call = true; // stale: this web view never had a document
        let early = sim.run(5, 70);
        assert!(!clears(&early));
        let all = sim.run(75, 110);
        assert!(clears(&all));
        assert!(has_log(&all, "reason=dead:never-loaded"));
        assert!(tries_restart(&all), "an engine death asks for a restart at once");
    }

    #[test]
    fn engine_death_clears_the_flag_before_the_restart() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = answer(&mut w, secs(t0, 20), &blank(), false);
        let a = answer(&mut w, secs(t0, 30), &blank(), false);
        assert!(has_log(&a, "evidence=engine"));
        let clear_at = a.iter().position(|x| matches!(x, Action::ClearStaleCall));
        let try_at = a.iter().position(|x| matches!(x, Action::TryRestart));
        assert!(clear_at.is_some() && try_at.is_some() && clear_at < try_at);
    }

    #[test]
    fn server_evidence_holds_until_the_server_answers() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = answer(&mut w, secs(t0, 20), &alb502(), false);
        let a = answer(&mut w, secs(t0, 30), &alb502(), false);
        assert!(!tries_restart(&a));
        assert!(has_log(&a, "evidence=server"));
        let s = snap(Some(OWNER), Some("tab-1"), true, false);
        let held = w.on_tick(secs(t0, 35), &s);
        assert_eq!(holds(&held), vec!["server".to_string()]);
        assert!(!tries_restart(&held));
        // The rebuilt page loads: the server answers, and the restart may go.
        let _ = w.on_webview_created(secs(t0, 45), "tab-2", 2, true);
        let ok = answer(&mut w, secs(t0, 70), &alive(), false);
        assert!(has_log(&ok, "the server answers"));
        let s2 = snap(Some(OWNER), Some("tab-2"), true, false);
        assert!(tries_restart(&w.on_tick(secs(t0, 70), &s2)));
    }

    #[test]
    fn network_down_holds_the_restart() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = answer(&mut w, secs(t0, 20), &blank(), false);
        let _ = answer(&mut w, secs(t0, 30), &blank(), false);
        assert!(w.restart.is_some());
        w.last_online = Some(false);
        let s = snap(Some(OWNER), Some("tab-1"), true, false);
        let a = w.on_tick(secs(t0, 61), &s);
        assert_eq!(holds(&a), vec!["network".to_string()]);
        assert!(!tries_restart(&a));
    }

    #[test]
    fn renderer_exit_waits_a_minute_before_restarting() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = w.on_process_failed(secs(t0, 30), 1, 1, false);
        let s = snap(Some(OWNER), Some("tab-1"), true, false);
        assert!(!tries_restart(&w.on_tick(secs(t0, 60), &s)));
        assert!(tries_restart(&w.on_tick(secs(t0, 90), &s)));
    }

    #[test]
    fn restart_hold_lines_are_throttled() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = w.on_process_failed(secs(t0, 30), 1, 1, false);
        assert_eq!(w.restart_hold_due(secs(t0, 100), "active"), Some(0));
        assert_eq!(w.restart_hold_due(secs(t0, 130), "active"), None);
        assert_eq!(w.restart_hold_due(secs(t0, 160), "active"), None);
        assert_eq!(
            w.restart_hold_due(secs(t0, 161), "call"),
            Some(2),
            "the next line says how many were left out"
        );
        assert_eq!(w.restart_hold_due(secs(t0, 800), "call"), Some(0));
        let mut idle = Watch::new();
        assert_eq!(idle.restart_hold_due(t0, "active"), None, "nothing pending");
    }

    #[test]
    fn signout_cancels_the_restart() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = w.on_process_failed(secs(t0, 30), 1, 1, false);
        let a = w.on_signed_out(secs(t0, 32));
        assert!(has_log(&a, "restart canceled reason=signed-out"));
        assert!(w.restart.is_none());
    }

    fn armed(t0: Instant) -> Watch {
        let mut w = loaded(t0);
        let _ = w.on_process_failed(secs(t0, 30), 1, 1, false);
        assert!(w.restart.is_some());
        w
    }

    #[test]
    fn ready_signals_cancel_the_restart() {
        let t0 = Instant::now();
        for state in ["available", "call"] {
            let mut w = armed(t0);
            let a = w.on_phone_state(secs(t0, 40), "tab-1", state);
            assert!(has_log(&a, "restart canceled reason=ready"), "{state}");
            assert!(w.restart.is_none(), "{state}");
        }
        // Another tab's word, or "connecting", changes nothing.
        let mut w = armed(t0);
        let _ = w.on_phone_state(secs(t0, 40), "tab-9", "available");
        let _ = w.on_phone_state(secs(t0, 41), "tab-1", "connecting");
        assert!(w.restart.is_some());
    }

    #[test]
    fn offline_cancels_only_with_the_agent_up() {
        let t0 = Instant::now();
        let mut w = armed(t0);
        // A halted page says offline: look at once.
        let a = w.on_phone_state(secs(t0, 40), "tab-1", "offline");
        assert!(has_log(&a, "checking whether the softphone is up"));
        assert_eq!(w.cur.as_ref().map(|c| c.next_probe_at), Some(secs(t0, 40)));
        // No agent: a stuck softphone, the restart stays pending.
        let _ = answer(&mut w, secs(t0, 41), &alive(), false);
        assert!(w.restart.is_some(), "offline with no agent is a stuck softphone");
        // The agent is up (a break, say): the softphone works.
        let up = set(page("p", true, "complete", Some(200)), "a", serde_json::Value::Bool(true));
        let b = answer(&mut w, secs(t0, 50), &up, false);
        assert!(has_log(&b, "restart canceled reason=ready signal=agent"));
        assert!(w.restart.is_none());
    }

    // ── Review fixes (v0.3.3 fix-up) ───────────────────────────────

    fn agent_up() -> String {
        set(page("p", true, "complete", Some(200)), "a", serde_json::Value::Bool(true))
    }

    #[test]
    fn backoff_escalates_when_deaths_are_not_probe_answers() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = answer(&mut w, secs(t0, 20), &alive(), false);
        let _ = answer(&mut w, secs(t0, 400), &alive(), false);
        let a = w.on_process_failed(secs(t0, 500), 1, 1, false);
        assert!(has_log(&a, "rebuild #1 scheduled in=10s"));
        let s = snap(Some(OWNER), Some("tab-1"), true, false);
        assert_eq!(rebuilds(&w.on_tick(secs(t0, 510), &s)), 1);
        let _ = w.on_webview_created(secs(t0, 512), "tab-2", 2, true);
        let _ = w.on_hooks(2, true);
        let b = answer(&mut w, secs(t0, 535), &alive(), false);
        assert_eq!(w.attempts, 1, "alive for seconds is not stable");
        assert!(!has_log(&b, "backoff reset"));
        let c = w.on_process_failed(secs(t0, 560), 2, 1, false);
        assert!(has_log(&c, "rebuild #2 scheduled in=30s"), "{:?}", logs(&c));
    }

    #[test]
    fn late_failure_is_no_sign_of_life() {
        let t0 = Instant::now();
        let mut sim = Sim::new(t0, loaded(t0));
        sim.page = None;
        let _ = sim.run(5, 40);
        let (gen, late_id, since) = {
            let c = sim.w.cur.as_ref().expect("cur");
            (c.gen, c.late_probe.expect("remembered"), c.no_answer_since)
        };
        assert!(since.is_some());
        let a = sim
            .w
            .on_probe_answer(secs(t0, 45), gen, late_id, ProbeOutcome::Failed(-2_147_467_259), false);
        assert!(has_log(&a, "probe late gen=1") && has_log(&a, "answered=0"));
        let c = sim.w.cur.as_ref().expect("cur");
        assert_eq!(c.no_answer_since, since, "a late error proves nothing");
        assert!(c.late_probe.is_none());
        // The silence keeps counting from the first timeout.
        let all = sim.run(45, 185);
        assert!(has_log(&all, "dead gen=1 reason=unresponsive"));
    }

    #[test]
    fn later_navigation_that_never_commits_is_stalled() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = answer(&mut w, secs(t0, 20), &alive(), false);
        let _ = w.on_nav_starting(1, nav_start(2, secs(t0, 100)));
        let mut sim = Sim::new(t0, w);
        sim.page = None;
        let early = sim.run(105, 170);
        assert!(!has_log(&early, "scheduled"), "under 75 s in flight is still a load");
        let all = sim.run(175, 230);
        assert!(has_log(&all, "dead gen=1 reason=dead:nav-stalled call-flag=0"));
        assert!(has_log(&all, "rebuild #1 scheduled"));
        assert!(!clears(&all), "the old document may still be there");
        assert!(!tries_restart(&all), "unclear evidence waits until a page answers");
        assert!(sim
            .w
            .restart
            .as_ref()
            .is_some_and(|r| r.evidence == Evidence::Unclear));
    }

    #[test]
    fn stalled_navigation_with_a_call_flag_is_held_at_most_fifteen_minutes() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = answer(&mut w, secs(t0, 20), &alive(), false);
        let _ = w.on_nav_starting(1, nav_start(2, secs(t0, 100)));
        let mut sim = Sim::new(t0, w);
        sim.page = None;
        sim.call = true;
        let held = sim.run(105, 1000);
        assert!(has_log(
            &held,
            "held gen=1 reason=call-flag trigger=dead:nav-stalled max=900s"
        ));
        assert!(!clears(&held) && !has_log(&held, "scheduled"));
        let expired = sim.run(1005, 1200);
        assert!(has_log(&expired, "held expired gen=1 trigger=dead:nav-stalled"));
        assert!(clears(&expired));
        assert!(has_log(&expired, "scheduled"));
    }

    #[test]
    fn engine_death_upgrades_a_pending_server_restart() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = answer(&mut w, secs(t0, 20), &alb502(), false);
        let a = answer(&mut w, secs(t0, 30), &alb502(), false);
        assert!(has_log(&a, "evidence=server"));
        assert!(!tries_restart(&a));
        let s = snap(Some(OWNER), Some("tab-1"), true, false);
        assert_eq!(rebuilds(&w.on_tick(secs(t0, 40), &s)), 1);
        let _ = w.on_webview_created(secs(t0, 43), "tab-2", 2, true);
        let _ = w.on_hooks(2, true);
        let _ = w.on_nav_starting(2, nav_start(5, secs(t0, 43)));
        let done = NavDone {
            id: 5,
            at: secs(t0, 44),
            ok: false,
            err: 14,
            http: Some(0),
            source: Some(PageKind::Blank),
        };
        let _ = w.on_nav_completed(secs(t0, 44), 2, done);
        let _ = answer(&mut w, secs(t0, 70), &blank(), false);
        let b = answer(&mut w, secs(t0, 80), &blank(), false);
        assert!(has_log(
            &b,
            "restart evidence upgraded from=server to=engine reason=dead:blank"
        ));
        assert!(tries_restart(&b));
    }

    #[test]
    fn unpinned_tab_never_takes_the_rebuild_ticket() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        w.rebuild = Some(test_rebuild(
            7,
            Trigger::Dead(DeadReason::Blank),
            Stage::Closing { since: secs(t0, 10) },
        ));
        let a = w.on_webview_created(secs(t0, 11), "tab-2", 2, false);
        assert!(!has_log(&a, "rebuild opened"));
        assert!(w.open_step_allowed(7), "the open step still runs, and adopts the tab");
        let b = w.finish_rebuild(7, "adopted");
        assert!(has_log(&b, "rebuild done how=adopted id=7"));
        assert!(w.rebuild.is_none());
        // A waiting re-create is left to adopt a sidebar tab; the always-on
        // tab supersedes it.
        let mut v = loaded(t0);
        v.rebuild = Some(test_rebuild(8, Trigger::Missing, Stage::Waiting { at: secs(t0, 50) }));
        let _ = v.on_webview_created(secs(t0, 20), "tab-3", 3, false);
        assert!(v.rebuild.is_some());
        let c = v.on_webview_created(secs(t0, 21), "tab-4", 4, true);
        assert!(has_log(&c, "rebuild superseded id=8 gen=4 trigger=missing"));
        assert!(v.rebuild.is_none());
    }

    #[test]
    fn call_flag_at_fire_time_cancels_an_ambiguous_rebuild() {
        let t0 = Instant::now();
        let flagged = snap(Some(OWNER), Some("tab-1"), true, true);
        let mut w = loaded(t0);
        w.rebuild = Some(test_rebuild(
            5,
            Trigger::Dead(DeadReason::NoApp(Some(200))),
            Stage::Waiting { at: secs(t0, 40) },
        ));
        let a = w.on_tick(secs(t0, 40), &flagged);
        assert!(has_log(&a, "rebuild canceled reason=call id=5"));
        assert_eq!(rebuilds(&a), 0);
        // An unambiguous death goes ahead: the page is gone, the flag is stale.
        let mut v = loaded(t0);
        v.rebuild = Some(test_rebuild(
            6,
            Trigger::Dead(DeadReason::Blank),
            Stage::Waiting { at: secs(t0, 40) },
        ));
        assert_eq!(rebuilds(&v.on_tick(secs(t0, 40), &flagged)), 1);
    }

    #[test]
    fn stale_call_flag_hold_on_a_page_with_no_app_ends() {
        let t0 = Instant::now();
        let mut sim = Sim::new(t0, loaded(t0));
        sim.call = true;
        sim.page = Some(page("p", false, "complete", Some(200)).to_string());
        let early = sim.run(5, 205);
        assert!(has_log(&early, "held gen=1 reason=call-flag"));
        assert!(!clears(&early) && !has_log(&early, "scheduled"), "not before 3 minutes");
        let after = sim.run(210, 230);
        assert!(has_log(&after, "held expired gen=1 trigger=dead:no-app:200"));
        assert!(clears(&after));
        assert!(has_log(&after, "rebuild #1 scheduled in=10s"));
        // The shell cleared the stale flag: the rebuild goes ahead.
        sim.call = false;
        assert_eq!(rebuilds(&sim.run(235, 245)), 1);
    }

    #[test]
    fn agent_alone_does_not_cancel_the_restart() {
        let t0 = Instant::now();
        let mut w = armed(t0);
        let a = answer(&mut w, secs(t0, 45), &agent_up(), false);
        assert!(!has_log(&a, "restart canceled"));
        assert!(w.restart.is_some(), "the agent alone may be a wrong-person arrival");
        let _ = w.on_phone_state(secs(t0, 50), "tab-1", "offline");
        let b = answer(&mut w, secs(t0, 51), &agent_up(), false);
        assert!(has_log(&b, "restart canceled reason=ready signal=agent"));
        // "offline" from another page generation does not count.
        let mut v = armed(t0);
        let _ = v.on_phone_state(secs(t0, 40), "tab-1", "offline");
        let _ = v.on_webview_created(secs(t0, 42), "tab-2", 2, true);
        let c = answer(&mut v, secs(t0, 70), &agent_up(), false);
        assert!(!has_log(&c, "restart canceled"));
        assert!(v.restart.is_some());
    }

    #[test]
    fn silence_without_load_events_never_counts_as_never_loaded() {
        let t0 = Instant::now();
        // The hooks failed (silence proves nothing), or no real navigation
        // start ever arrived.
        let mut no_hooks = Watch::new();
        let _ = no_hooks.on_webview_created(t0, "tab-1", 1, true);
        let _ = no_hooks.on_hooks(1, false);
        let _ = no_hooks.on_nav_starting(1, nav_start(1, t0));
        for w in [no_hooks, watched(t0)] {
            let mut sim = Sim::new(t0, w);
            sim.page = None;
            sim.call = true;
            let all = sim.run(5, 1800);
            assert!(!clears(&all));
            assert!(!tries_restart(&all));
            assert_eq!(rebuilds(&all), 0);
            assert!(!has_log(&all, "never-loaded"));
            assert!(has_log(&all, "no answer during a call: waiting"));
        }
    }

    #[test]
    fn canceled_first_load_is_never_loaded_whatever_its_address() {
        let t0 = Instant::now();
        let mut w = watched(t0);
        let _ = w.on_nav_starting(1, nav_start(1, t0));
        let _ = w.on_nav_completed(secs(t0, 1), 1, nav_done(1, secs(t0, 1), false, 14, Some(0)));
        let mut sim = Sim::new(t0, w);
        sim.page = None;
        let all = sim.run(5, 80);
        assert!(has_log(&all, "reason=dead:never-loaded"));
        assert!(tries_restart(&all), "a load cut off before any document is the engine");
    }

    #[test]
    fn unresponsive_page_whose_softphone_came_up_is_not_rebuilt() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let _ = answer(&mut w, secs(t0, 20), &agent_up(), false);
        let mut sim = Sim::new(t0, w);
        sim.page = None;
        let all = sim.run(25, 900);
        assert_eq!(rebuilds(&all), 0);
        assert!(!has_log(&all, "scheduled"));
        assert!(has_log(&all, "the softphone was up in this page, not rebuilt"));
        // The same silence where the softphone never came up is rebuilt.
        let mut sim2 = Sim::new(t0, loaded(t0));
        sim2.page = None;
        assert!(has_log(&sim2.run(5, 300), "dead gen=1 reason=unresponsive"));
    }

    #[test]
    fn strike_lines_are_always_written() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let a1 = answer(&mut w, secs(t0, 20), &alb502(), false);
        let a2 = answer(&mut w, secs(t0, 30), &alb502(), false);
        assert!(has_log(&a1, "verdict=dead:no-app:502") && has_log(&a1, "strikes=1"));
        assert!(
            has_log(&a2, "verdict=dead:no-app:502") && has_log(&a2, "strikes=2"),
            "the confirming strike is written too"
        );
        let probe_at = logs(&a2).iter().position(|m| m.contains("strikes=2"));
        let dead_at = logs(&a2).iter().position(|m| m.starts_with("dead gen=1"));
        assert!(probe_at.is_some() && dead_at.is_some() && probe_at < dead_at);
    }

    #[test]
    fn owner_gone_follows_ensure_and_sign_out() {
        let t0 = Instant::now();
        let mut w = Watch::new();
        assert!(w.owner_gone());
        let _ = w.on_ensure(t0, OWNER, None);
        assert!(!w.owner_gone(), "a first open that failed can still be retried");
        let _ = w.on_signed_out(t0);
        assert!(w.owner_gone());
    }

    /// An HRESULT is written as 0x........: a code, not a number.
    fn long_digit_run(s: &str) -> bool {
        let chars: Vec<char> = s.chars().collect();
        let (mut i, mut run) = (0, 0);
        while i < chars.len() {
            if chars[i] == '0' && chars.get(i + 1) == Some(&'x') {
                i += 2;
                while i < chars.len() && chars[i].is_ascii_hexdigit() {
                    i += 1;
                }
                run = 0;
                continue;
            }
            if chars[i].is_ascii_digit() {
                run += 1;
                if run >= 5 {
                    return true;
                }
            } else {
                run = 0;
            }
            i += 1;
        }
        false
    }

    /// No log line may carry what the PHI rule forbids: an id, a query
    /// string, an e-mail address or a long number (counters and durations
    /// under their own keys aside).
    fn assert_phi_safe(lines: &[String]) {
        const NUMERIC_KEYS: [&str; 10] =
            ["id", "gen", "nav", "ms", "res", "in", "dead-for", "held-for", "strikes", "after"];
        for line in lines {
            assert!(!line.contains('@') && !line.contains('?'), "{line}");
            let chars: Vec<char> = line.chars().collect();
            let uuid = chars.windows(36).any(|w| {
                w.iter().enumerate().all(|(i, c)| match i {
                    8 | 13 | 18 | 23 => *c == '-',
                    _ => c.is_ascii_hexdigit(),
                })
            });
            assert!(!uuid, "{line}");
            for token in line.split_whitespace() {
                let numeric = token
                    .split_once('=')
                    .is_some_and(|(key, _)| NUMERIC_KEYS.contains(&key));
                assert!(numeric || !long_digit_run(token), "{line}");
            }
        }
    }

    #[test]
    fn log_lines_are_phi_safe() {
        let t0 = Instant::now();
        let client = "9b2e8c1a-0d4f-4e6a-8b7c-1f2e3d4c5b6a";
        let nasty_path = format!(
            "/manage/{COMPANY}/clients/{client}/jane.doe@example.com/57155501420?phone=5715550142&name=Jane"
        );
        let nasty_url = format!("https://platform.vistainterface.com{nasty_path}");
        let mut all: Vec<Action> = Vec::new();
        // A page with an id-laden address that answers, then dies as a 502.
        let mut w = watched(t0);
        let mut s = nav_start(1, t0);
        s.target = log_target(&nasty_url);
        all.extend(w.on_nav_starting(1, s));
        all.extend(w.on_nav_completed(secs(t0, 1), 1, nav_done(1, secs(t0, 1), false, 0, Some(502))));
        let mut sim = Sim::new(t0, w);
        sim.page = Some(set(
            page("p", true, "complete", Some(200)),
            "p",
            serde_json::json!(nasty_path),
        ));
        all.extend(sim.run(5, 100));
        sim.page = Some(set(
            page("p", false, "complete", Some(502)),
            "p",
            serde_json::json!(nasty_path),
        ));
        all.extend(sim.run(105, 500));
        // A foreign sign-in page, then an error page during a call flag.
        let mut w2 = watched(t0);
        let mut s2 = nav_start(9, t0);
        s2.target = log_target("https://accounts.example.com/signin?email=jane@example.com&code=123456789");
        all.extend(w2.on_nav_starting(1, s2));
        let mut sim2 = Sim::new(t0, w2);
        sim2.page = Some(error_page());
        sim2.call = true;
        all.extend(sim2.run(5, 300));
        // A stalled navigation under a call flag, then silence.
        let mut w3 = loaded(t0);
        let mut s3 = nav_start(2, secs(t0, 100));
        s3.target = log_target(&nasty_url);
        all.extend(w3.on_nav_starting(1, s3));
        let mut sim3 = Sim::new(t0, w3);
        sim3.page = None;
        sim3.call = true;
        all.extend(sim3.run(105, 1300));
        let lines = logs(&all);
        assert!(lines.len() > 20, "the scenarios log");
        assert!(lines.iter().any(|l| l.contains("platform:/manage/:id/clients/:id/:x/:n")));
        assert_phi_safe(&lines);
    }

    // ── Decision 3: a stuck softphone restarts VISTA when safe ──────────

    /// A running voice page: Streams loaded, the hook in, no agent.
    fn stuck_page() -> String {
        let mut v = page("p", true, "complete", Some(200));
        v["c"] = serde_json::Value::Bool(true);
        v["q"] = serde_json::Value::Bool(true);
        v.to_string()
    }

    fn working_page() -> String {
        let mut v = page("p", true, "complete", Some(200));
        v["c"] = serde_json::Value::Bool(true);
        v["q"] = serde_json::Value::Bool(true);
        v["a"] = serde_json::Value::Bool(true);
        v.to_string()
    }

    /// A loaded Phone tab whose first softphone worked (probe at 25 s).
    fn loaded_up(t0: Instant) -> Watch {
        let mut w = loaded(t0);
        let _ = answer(&mut w, secs(t0, 25), &working_page(), false);
        w
    }

    /// Stuck answers every minute from `from` to `to` seconds (both ends);
    /// the actions of the last one.
    fn down_every_minute(w: &mut Watch, t0: Instant, from: u64, to: u64) -> Vec<Action> {
        let mut last = Vec::new();
        let mut t = from;
        while t <= to {
            last = answer(w, secs(t0, t), &stuck_page(), false);
            t += 60;
        }
        last
    }

    fn stuck_armed(w: &Watch) -> bool {
        w.restart.as_ref().is_some_and(|r| r.trigger == Trigger::SoftphoneStuck)
    }

    #[test]
    fn softphone_down_six_minutes_arms_the_restart() {
        let t0 = Instant::now();
        let mut w = loaded_up(t0);
        let a = down_every_minute(&mut w, t0, 30, 330);
        assert!(!stuck_armed(&w) && !tries_restart(&a), "five minutes is not yet stuck");
        let c = answer(&mut w, secs(t0, 390), &stuck_page(), false);
        assert!(has_log(&c, "softphone stuck signal=probe down-for=360s asks=0"), "{:?}", logs(&c));
        assert!(has_log(&c, "restart pending reason=softphone-stuck evidence=engine"));
        assert!(stuck_armed(&w));
        assert!(tries_restart(&c), "engine evidence asks the shell at once (it applies the safety test)");
    }

    #[test]
    fn a_working_softphone_starts_the_stuck_clock_over() {
        let t0 = Instant::now();
        let mut w = loaded_up(t0);
        let _ = down_every_minute(&mut w, t0, 30, 150);
        let _ = answer(&mut w, secs(t0, 200), &working_page(), false);
        let a = down_every_minute(&mut w, t0, 260, 560);
        assert!(!stuck_armed(&w) && !tries_restart(&a), "the clock restarted at 260 s");
        let _ = answer(&mut w, secs(t0, 620), &stuck_page(), false);
        assert!(stuck_armed(&w));
    }

    #[test]
    fn the_page_asking_twice_arms_the_restart_once_never_once() {
        let t0 = Instant::now();
        let mut w = loaded_up(t0);
        let (id, a) = w.on_page_reconnect(secs(t0, 80));
        assert!(id.is_some());
        assert!(!stuck_armed(&w) && !tries_restart(&a), "one ask (a Reconnect press) is not stuck");
        let _ = w.on_webview_created(secs(t0, 82), "tab-2", 2, true);
        let _ = w.on_hooks(2, true);
        let (id2, b) = w.on_page_reconnect(secs(t0, 160));
        assert!(id2.is_some(), "the rebuild still runs while the restart waits");
        assert!(has_log(&b, "softphone stuck signal=page-asked"), "{:?}", logs(&b));
        assert!(stuck_armed(&w) && tries_restart(&b));
    }

    #[test]
    fn asks_with_a_working_softphone_between_never_add_up() {
        let t0 = Instant::now();
        let mut w = loaded_up(t0);
        let _ = w.on_page_reconnect(secs(t0, 80));
        let _ = w.on_webview_created(secs(t0, 82), "tab-2", 2, true);
        let _ = w.on_hooks(2, true);
        let _ = w.on_phone_state(secs(t0, 120), "tab-2", "available");
        let (_, a) = w.on_page_reconnect(secs(t0, 4000));
        assert!(!stuck_armed(&w) && !tries_restart(&a));
    }

    #[test]
    fn the_agent_coming_up_cancels_a_stuck_restart() {
        let t0 = Instant::now();
        let mut w = loaded_up(t0);
        let _ = down_every_minute(&mut w, t0, 30, 390);
        assert!(stuck_armed(&w));
        let a = answer(&mut w, secs(t0, 460), &working_page(), false);
        assert!(has_log(&a, "restart canceled reason=softphone-up signal=agent"), "{:?}", logs(&a));
        assert!(w.restart.is_none());
    }

    #[test]
    fn available_cancels_a_stuck_restart() {
        let t0 = Instant::now();
        let mut w = loaded_up(t0);
        let _ = down_every_minute(&mut w, t0, 30, 390);
        assert!(stuck_armed(&w));
        let a = w.on_phone_state(secs(t0, 410), "tab-1", "available");
        assert!(has_log(&a, "restart canceled reason=ready signal=available"));
        assert!(w.restart.is_none());
    }

    #[test]
    fn the_agent_never_cancels_a_dead_tab_restart() {
        let t0 = Instant::now();
        let mut w = armed(t0);
        let reason = w.restart_reason();
        let _ = answer(&mut w, secs(t0, 45), &working_page(), false);
        assert_eq!(w.restart_reason(), reason, "only a stuck-softphone restart is canceled by the agent alone");
    }

    #[test]
    fn other_pages_and_signed_out_never_count_as_stuck() {
        let t0 = Instant::now();
        let mut w = loaded_up(t0);
        let mut other = serde_json::from_str::<serde_json::Value>(&stuck_page()).unwrap();
        other["p"] = serde_json::Value::String(format!("/manage/{COMPANY}/clients"));
        let _ = answer(&mut w, secs(t0, 30), &other.to_string(), false);
        let _ = answer(&mut w, secs(t0, 900), &other.to_string(), false);
        assert!(w.restart.is_none(), "not the voice page");
        // Streams not loaded (no phone seat, a page that never started one).
        let mut no_streams = serde_json::from_str::<serde_json::Value>(&stuck_page()).unwrap();
        no_streams["q"] = serde_json::Value::Bool(false);
        let _ = answer(&mut w, secs(t0, 1000), &no_streams.to_string(), false);
        let _ = answer(&mut w, secs(t0, 1500), &no_streams.to_string(), false);
        assert!(w.restart.is_none(), "no softphone was ever started");
        // Signed out: the clock is gone and nothing arms.
        let mut v = loaded_up(t0);
        let _ = answer(&mut v, secs(t0, 30), &stuck_page(), false);
        let _ = v.on_signed_out(secs(t0, 100));
        let _ = answer(&mut v, secs(t0, 500), &stuck_page(), false);
        assert!(v.restart.is_none());
    }

    #[test]
    fn a_new_person_starts_the_stuck_clock_over() {
        let t0 = Instant::now();
        let mut w = loaded_up(t0);
        let (_, _) = w.on_ensure(t0, OWNER, None);
        let _ = answer(&mut w, secs(t0, 30), &stuck_page(), false);
        let (_, _) = w.on_ensure(secs(t0, 300), OTHER, Some(OWNER));
        let _ = answer(&mut w, secs(t0, 400), &stuck_page(), false);
        assert!(w.restart.is_none(), "the other person's clock began at 400 s");
    }

    #[test]
    fn stuck_restart_evidence_is_the_engine_unless_offline() {
        assert_eq!(restart_evidence(Trigger::SoftphoneStuck, Some(NavClass::Network), Some(true)), Evidence::Engine);
        assert_eq!(restart_evidence(Trigger::SoftphoneStuck, None, Some(false)), Evidence::Network);
        assert!(Trigger::SoftphoneStuck.arms_restart());
        assert!(!unambiguous(Trigger::SoftphoneStuck), "never clears a call flag");
        assert_eq!(Trigger::SoftphoneStuck.word(), "softphone-stuck");
    }

    #[test]
    fn a_first_softphone_that_never_came_up_is_left_to_the_page() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let mut t = 30;
        let mut tried = false;
        while t <= 420 {
            let a = answer(&mut w, secs(t0, t), &stuck_page(), false);
            tried |= tries_restart(&a);
            t += 60;
        }
        let (_, b) = w.on_page_reconnect(secs(t0, 430));
        assert!(w.restart.is_none() && !tried && !tries_restart(&b),
            "Connect down or no Connect user: a restart cures nothing");
    }

    #[test]
    fn a_sleep_gap_starts_the_stuck_clock_over() {
        let t0 = Instant::now();
        let mut w = loaded_up(t0);
        let _ = answer(&mut w, secs(t0, 30), &stuck_page(), false);
        // Ten hours asleep: the first answer after waking is not 10 h down.
        let a = answer(&mut w, secs(t0, 36_000), &stuck_page(), false);
        assert!(w.restart.is_none() && !tries_restart(&a), "{:?}", logs(&a));
        let mut t = 36_000;
        while t < 36_000 + 360 {
            t += 60;
            let _ = answer(&mut w, secs(t0, t), &stuck_page(), false);
        }
        assert!(stuck_armed(&w), "six watched minutes after waking");
    }

    #[test]
    fn offline_never_counts_as_stuck() {
        let t0 = Instant::now();
        let mut w = loaded_up(t0);
        let mut off = serde_json::from_str::<serde_json::Value>(&stuck_page()).unwrap();
        off["o"] = serde_json::Value::Bool(false);
        let mut t = 30;
        while t < 1000 {
            let _ = answer(&mut w, secs(t0, t), &off.to_string(), false);
            t += 60;
        }
        assert!(w.restart.is_none());
    }

    /// v0.3.8 review: the page's AGENT_READY sentinel means "close the
    /// sign-in window" (it is sent on start and on every reconnect, working
    /// softphone or not), so the shell no longer hands it to the watch. Two
    /// asks with only a stuck probe between arm the restart; the probe's
    /// agent (or Available) is what counts as working.
    #[test]
    fn asks_with_only_a_stuck_page_between_arm_the_restart() {
        let t0 = Instant::now();
        let mut w = loaded_up(t0);
        let _ = w.on_page_reconnect(secs(t0, 80));
        let _ = w.on_webview_created(secs(t0, 82), "tab-2", 2, true);
        let _ = w.on_hooks(2, true);
        let _ = answer(&mut w, secs(t0, 120), &stuck_page(), false);
        let (_, a) = w.on_page_reconnect(secs(t0, 200));
        assert!(stuck_armed(&w) && tries_restart(&a), "{:?}", logs(&a));
        let b = answer(&mut w, secs(t0, 260), &working_page(), false);
        assert!(has_log(&b, "restart canceled reason=softphone-up signal=agent"), "{:?}", logs(&b));
        assert!(w.restart.is_none());
    }

    /// The first softphone of a run never came up (an Amazon outage, say):
    /// the page asking for fresh tabs all night never restarts VISTA (M1),
    /// now that its "close the sign-in window" signal no longer counts.
    #[test]
    fn a_softphone_that_never_worked_this_run_never_restarts() {
        let t0 = Instant::now();
        let mut w = loaded(t0);
        let mut t = 80;
        let mut gen = 2;
        while t < 4000 {
            let (_, a) = w.on_page_reconnect(secs(t0, t));
            assert!(!stuck_armed(&w) && !tries_restart(&a), "ask at {t}s: {:?}", logs(&a));
            let _ = w.on_webview_created(secs(t0, t + 2), &format!("tab-{gen}"), gen, true);
            let _ = w.on_hooks(gen, true);
            let _ = answer(&mut w, secs(t0, t + 40), &stuck_page(), false);
            gen += 1;
            t += 600;
        }
        assert!(w.restart.is_none());
    }

    #[test]
    fn a_pending_dead_tab_restart_is_left_alone_by_a_stuck_softphone() {
        let t0 = Instant::now();
        let mut w = armed(t0);
        let reason = w.restart_reason();
        let _ = answer(&mut w, secs(t0, 40), &working_page(), false);
        let _ = answer(&mut w, secs(t0, 50), &stuck_page(), false);
        let _ = answer(&mut w, secs(t0, 500), &stuck_page(), false);
        assert_eq!(w.restart_reason(), reason);
    }
}
