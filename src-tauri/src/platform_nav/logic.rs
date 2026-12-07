//! The Platform tab's navigation rule: the pure decision (v0.3.9).
//!
//! Owner, 2026-12-07: a plain same-window link on the Platform home page
//! (app.vistainterface.com/dashboard/tasks) turned the PLATFORM tab itself into
//! Interface. That tab can't be closed and must always show Platform. This
//! rule decides every top-level navigation of that tab: stay (Allow), leave it
//! where it is and open the address in the system browser (ToBrowser), restart
//! the Platform sign-in from scratch (ReloadPlatform), or just refuse
//! (Block).
//!
//! Plain strings in, a decision out (the strings are `Url::as_str()`, already
//! normalized by the url crate: lower-case scheme and host, no default port,
//! no dot segments). No Tauri, no WebView2, no clock of its own, so all of it
//! runs under `cargo test`: the tests are at the bottom, and CI runs them
//! through `src-tauri/tests/platform_nav_logic.rs`, which includes this file
//! by path (that test binary links nothing of Tauri). The wiring is
//! `../platform_nav.rs`.
//!
//! Panic safety (runs inside a WebView2 navigation callback): no indexing into
//! strings, no `Instant - Duration`.

use std::time::{Duration, Instant};

/// The Platform host. lib.rs PLATFORM_HOST and phone_recovery's are the same
/// string; a test below keeps this one in step with phone_recovery's.
pub const PLATFORM_HOST: &str = "platform.vistainterface.com";
/// Where sign-in lives (vista-interface): an unauthenticated Platform tab is
/// sent to https://app.vistainterface.com/login, and after signing in
/// Interface hands back to Platform via platform.../api/auth/exchange.
pub const INTERFACE_HOST: &str = "app.vistainterface.com";
/// The shell's own bridge sentinels (lib.rs, phone_recovery SENTINEL_PREFIX).
pub const SENTINEL_PREFIX: &str = "https://vista-desktop.invalid/";

/// After an automatic Platform restart (ReloadPlatform), the next one is held
/// this long: a sign-in that keeps dumping on Interface can never spin the
/// Platform tab in a loop. Every cycle needs a person to type a password, so a
/// real second sign-in inside this gap is unlikely; if one happens the
/// Interface page opens in the browser instead and the tab stays on sign-in.
pub const RESTART_GAP: Duration = Duration::from_secs(30);

/// What the Platform tab does with one top-level navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavDecision {
    /// Let the tab go there.
    Allow,
    /// Cancel it; open the address in the system browser.
    ToBrowser,
    /// Cancel it; load the Platform address in the tab again. Interface lost
    /// the post-login target and is about to show its own dashboard: starting
    /// over at Platform runs Platform -> login -> exchange properly.
    ReloadPlatform,
    /// Cancel it; open nothing (bridge sentinels the tab doesn't handle, and
    /// schemes that must never reach the system shell: file:, data:, ...).
    Block,
}

impl NavDecision {
    /// A word for a log line.
    pub fn word(self) -> &'static str {
        match self {
            NavDecision::Allow => "allow",
            NavDecision::ToBrowser => "to-browser",
            NavDecision::ReloadPlatform => "reload-platform",
            NavDecision::Block => "block",
        }
    }
}

/// The parts of an address the rule looks at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parts {
    /// Lower-cased scheme, without the colon.
    pub scheme: String,
    /// Lower-cased host ("" when there is none).
    pub host: String,
    /// The authority carried user info (`user@host`) or an explicit port.
    /// None of the allowed pages ever does: such an address never matches.
    pub odd_authority: bool,
    /// The path (before ? and #), as written ("" when there is none).
    pub path: String,
}

/// Split an absolute address. None when it has no scheme.
pub fn parts(url: &str) -> Option<Parts> {
    let url = url.trim();
    let (scheme, rest) = url.split_once(':')?;
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')
    {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    let Some(after) = rest.strip_prefix("//") else {
        // mailto:, about:blank, data:, ...: no authority.
        return Some(Parts {
            scheme,
            host: String::new(),
            odd_authority: false,
            path: rest.to_string(),
        });
    };
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let authority = after.get(..end).unwrap_or("");
    let tail = after.get(end..).unwrap_or("");
    let has_user = authority.contains('@');
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let (host, has_port) = match host_port.rsplit_once(':') {
        // An IPv6 literal's colons sit inside [...]; such a host never
        // matches anything below anyway.
        Some((h, _)) if !host_port.ends_with(']') => (h, true),
        _ => (host_port, false),
    };
    let path_end = tail.find(['?', '#']).unwrap_or(tail.len());
    Some(Parts {
        scheme,
        host: host.to_ascii_lowercase(),
        odd_authority: has_user || has_port,
        path: tail.get(..path_end).unwrap_or("").to_string(),
    })
}

/// `path` is `prefix` itself, or below it (`prefix/...`). A trailing slash on
/// `path` counts as the page itself.
fn at_or_below(path: &str, prefix: &str) -> bool {
    match path.strip_prefix(prefix) {
        Some("") | Some("/") => true,
        Some(rest) => rest.starts_with('/'),
        None => false,
    }
}

/// No dot segments (the url crate removes them; this is belt and braces so a
/// raw "/login/../dashboard" can't pass as a sign-in page).
fn clean_path(path: &str) -> bool {
    !path.split('/').any(|seg| {
        let s = seg.to_ascii_lowercase();
        s == "." || s == ".." || s.contains("%2e")
    })
}

/// https, no user info, no explicit port.
fn plain_https(p: &Parts) -> bool {
    p.scheme == "https" && !p.odd_authority && !p.host.is_empty()
}

/// `host` is `domain` or one of its subdomains.
fn host_in(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|sub| sub.ends_with('.') && sub.len() > 1)
}

/// The Interface pages of the sign-in round trip (vista-interface, read
/// 2026-12-07: app/login, middleware.ts's public paths, app/auth/callback,
/// app/api/auth/{exchange,handoff-prepare}, app/set-password). Generous on
/// purpose: a sign-in that breaks is far worse than a page that stays.
/// - `/` : the app host always redirects it to /login;
/// - `/login` (any query: ?redirect=, ?auth_error=, ...);
/// - `/set-password` (invite and reset links land here);
/// - `/auth/...` (email-link callback / confirm);
/// - `/api/auth/...` (exchange, handoff-prepare);
/// - `/admin/login`, `/admin/set-password` (the app host redirects /admin to
///   /login; harmless).
pub fn is_signin_path(path: &str) -> bool {
    if !clean_path(path) {
        return false;
    }
    path.is_empty()
        || path == "/"
        || at_or_below(path, "/login")
        || at_or_below(path, "/set-password")
        || at_or_below(path, "/auth")
        || at_or_below(path, "/api/auth")
        || at_or_below(path, "/admin/login")
        || at_or_below(path, "/admin/set-password")
}

/// An Interface sign-in page (https on the app host, a sign-in path).
pub fn is_interface_signin(p: &Parts) -> bool {
    plain_https(p) && p.host == INTERFACE_HOST && is_signin_path(&p.path)
}

/// The Interface dashboard (where its login goes when it has no Platform
/// target to hand back to).
fn is_interface_dashboard(p: &Parts) -> bool {
    plain_https(p) && p.host == INTERFACE_HOST && at_or_below(&p.path, "/dashboard")
}

/// Amazon Connect / AWS sign-in pages (lib.rs is_auth_popup_host, minus
/// `*.amazonaws.com`: that is AWS's service-endpoint domain, S3 files and API
/// endpoints, never a sign-in page; a file link there opens in the browser
/// instead of replacing Platform).
pub fn is_connect_auth_host(host: &str) -> bool {
    host.ends_with(".my.connect.aws")
        || host.ends_with(".awsapps.com")
        || host.ends_with(".aws.amazon.com")
        || host.ends_with(".amazoncognito.com")
        || host == "signin.aws.amazon.com"
}

/// A provider whose sign-in or onboarding runs IN the Platform tab and then
/// sends the person back to Platform (vista-platform, read 2026-12-07):
/// - Stripe: Payments -> "Connect Stripe" sets window.location to a Stripe
///   Account Link (connect.stripe.com/setup/...), which returns to
///   /manage/<id>/payments; Checkout (checkout.stripe.com) and the 3-D Secure
///   redirect (hooks.stripe.com) return the same way.
/// - Meta: Marketing -> Instagram -> "Connect Instagram" is a same-tab link to
///   /api/manage/instagram/connect/start, which redirects to
///   www.facebook.com/v25.0/dialog/oauth and back to Platform's callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Provider {
    Stripe,
    Meta,
}

fn provider_of(host: &str) -> Option<Provider> {
    if host_in(host, "stripe.com") {
        Some(Provider::Stripe)
    } else if host_in(host, "facebook.com")
        || host_in(host, "instagram.com")
        || host_in(host, "meta.com")
    {
        Some(Provider::Meta)
    } else {
        None
    }
}

/// Where a provider flow may START from a Platform page. Only the flow's own
/// entry addresses: a plain link to the provider's site (a spa's Facebook
/// page, the Stripe dashboard) still opens in the browser.
fn is_provider_entry(p: &Parts) -> bool {
    if !plain_https(p) {
        return false;
    }
    match p.host.as_str() {
        "checkout.stripe.com" | "hooks.stripe.com" => true,
        // Account Links (onboarding, /setup/..., /d/setup/...) and OAuth.
        // NOT /express/...: that is an Express-dashboard login link (Reports
        // -> Disputes opens it as a new tab; the page's same-tab fallback must
        // not strand Platform on Stripe's dashboard).
        "connect.stripe.com" => !at_or_below(&p.path, "/express"),
        "www.facebook.com" | "facebook.com" | "m.facebook.com" | "web.facebook.com" => {
            is_facebook_oauth_dialog(&p.path)
        }
        _ => false,
    }
}

/// /dialog/oauth or /v<major>.<minor>/dialog/oauth (Facebook Login).
fn is_facebook_oauth_dialog(path: &str) -> bool {
    let rest = match path.strip_prefix("/v") {
        Some(versioned) => {
            let Some((version, rest)) = versioned.split_once('/') else {
                return false;
            };
            if version.is_empty() || !version.chars().all(|c| c.is_ascii_digit() || c == '.') {
                return false;
            }
            format!("/{rest}")
        }
        None => path.to_string(),
    };
    at_or_below(&rest, "/dialog/oauth")
}

/// Decide one top-level navigation of the Platform tab.
///
/// `current` is the page the tab is on, or the last address it was let go to
/// while a redirect chain is still running (see platform_nav.rs: during a
/// chain the committed page is still the one the chain started from).
pub fn platform_tab_nav_decision(current: Option<&str>, target: &str) -> NavDecision {
    if target.starts_with(SENTINEL_PREFIX) {
        // A bridge sentinel the Platform tab doesn't handle as a navigation:
        // never load it (it would show an error page) and never open it.
        return NavDecision::Block;
    }
    let Some(t) = parts(target) else {
        return NavDecision::Block;
    };
    match t.scheme.as_str() {
        "https" => {}
        // about:blank holds no other site; any other about: page is refused.
        "about" => {
            let blank = t.path == "blank"
                || t.path.starts_with("blank?")
                || t.path.starts_with("blank#");
            return if blank {
                NavDecision::Allow
            } else {
                NavDecision::Block
            };
        }
        // Plain http (a downgrade of Platform, or any http site): never in
        // the tab; the browser is the right place for it.
        "http" => return NavDecision::ToBrowser,
        // Handed to the system's mail / phone apps, as the engine would.
        "mailto" | "tel" | "sms" => return NavDecision::ToBrowser,
        // file:, data:, javascript:, blob:, edge:, ms-*: and the rest never
        // reach the system shell from a page.
        _ => return NavDecision::Block,
    }
    if t.host.is_empty() {
        // "https:" with no host: nothing to load or open.
        return NavDecision::Block;
    }
    if t.odd_authority {
        // user@host or an explicit port: not one of ours, whatever the host.
        return NavDecision::ToBrowser;
    }
    if t.host == PLATFORM_HOST {
        return NavDecision::Allow;
    }
    let cur = current.and_then(parts);
    if t.host == INTERFACE_HOST {
        if is_interface_signin(&t) {
            return NavDecision::Allow;
        }
        if is_interface_dashboard(&t) && cur.as_ref().is_some_and(is_interface_signin) {
            return NavDecision::ReloadPlatform;
        }
        return NavDecision::ToBrowser;
    }
    if is_connect_auth_host(&t.host) {
        return NavDecision::Allow;
    }
    if is_provider_entry(&t) {
        return NavDecision::Allow;
    }
    // Inside a provider flow already: its own pages may follow each other.
    if let (Some(tp), Some(c)) = (provider_of(&t.host), cur.as_ref()) {
        if plain_https(c) && provider_of(&c.host) == Some(tp) {
            return NavDecision::Allow;
        }
    }
    NavDecision::ToBrowser
}

/// May the shell restart the Platform tab now (ReloadPlatform), given the last
/// automatic restart? At most one per RESTART_GAP.
pub fn may_restart_platform(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|t| now.saturating_duration_since(t) >= RESTART_GAP)
}

#[cfg(test)]
mod tests {
    use super::*;
    use NavDecision::*;

    const PLAT_HOME: &str = "https://platform.vistainterface.com/";
    const MANAGE: &str = "https://platform.vistainterface.com/manage/3fa85f64-5717-4562-b3fc-2c963f66afa6";
    const LOGIN: &str = "https://app.vistainterface.com/login";

    fn d(current: Option<&str>, target: &str) -> NavDecision {
        platform_tab_nav_decision(current, target)
    }

    #[test]
    fn platform_pages_are_allowed_from_anywhere() {
        for cur in [None, Some(PLAT_HOME), Some(LOGIN), Some("https://example.com/")] {
            assert_eq!(d(cur, PLAT_HOME), Allow);
            assert_eq!(d(cur, "https://platform.vistainterface.com"), Allow);
            assert_eq!(d(cur, MANAGE), Allow);
            assert_eq!(d(cur, &format!("{MANAGE}/voice")), Allow);
            assert_eq!(d(cur, &format!("{MANAGE}/pos?saleId=1#x")), Allow);
            assert_eq!(d(cur, "https://platform.vistainterface.com/voice/signin-complete"), Allow);
        }
    }

    #[test]
    fn login_round_trip_is_allowed() {
        // Platform (signed out) -> Interface login, with or without a target.
        assert_eq!(d(Some(PLAT_HOME), LOGIN), Allow);
        assert_eq!(d(Some(PLAT_HOME), "https://app.vistainterface.com/login/"), Allow);
        assert_eq!(
            d(
                Some(MANAGE),
                "https://app.vistainterface.com/login?redirect=https%3A%2F%2Fplatform.vistainterface.com%2Fmanage%2Fabc"
            ),
            Allow
        );
        assert_eq!(d(Some(LOGIN), "https://app.vistainterface.com/login?auth_error=session_invalid"), Allow);
        // The app host's root redirects to /login.
        assert_eq!(d(Some(PLAT_HOME), "https://app.vistainterface.com/"), Allow);
        assert_eq!(d(Some(PLAT_HOME), "https://app.vistainterface.com"), Allow);
        // Interface -> Platform exchange (the hand-back).
        assert_eq!(
            d(
                Some(LOGIN),
                "https://platform.vistainterface.com/api/auth/exchange?next=https%3A%2F%2Fplatform.vistainterface.com"
            ),
            Allow
        );
        // Interface's own auth routes, callback, set-password, admin login.
        assert_eq!(d(Some(LOGIN), "https://app.vistainterface.com/api/auth/exchange?next=x"), Allow);
        assert_eq!(d(Some(LOGIN), "https://app.vistainterface.com/api/auth/handoff-prepare"), Allow);
        assert_eq!(d(Some(LOGIN), "https://app.vistainterface.com/auth/callback?code=abc&next=/x"), Allow);
        assert_eq!(d(Some(LOGIN), "https://app.vistainterface.com/set-password#access_token=x"), Allow);
        assert_eq!(d(Some(LOGIN), "https://app.vistainterface.com/admin/login?mfa=1"), Allow);
        assert_eq!(d(Some(LOGIN), "https://app.vistainterface.com/admin/set-password"), Allow);
    }

    #[test]
    fn interface_pages_from_platform_go_to_the_browser() {
        // The 2026-12-07 incident: a same-window link on the Platform home.
        assert_eq!(d(Some(PLAT_HOME), "https://app.vistainterface.com/dashboard/tasks"), ToBrowser);
        assert_eq!(d(Some(MANAGE), "https://app.vistainterface.com/dashboard"), ToBrowser);
        assert_eq!(d(None, "https://app.vistainterface.com/dashboard/tasks"), ToBrowser);
        assert_eq!(d(Some(PLAT_HOME), "https://app.vistainterface.com/get-started"), ToBrowser);
        assert_eq!(d(Some(PLAT_HOME), "https://app.vistainterface.com/sign/tok"), ToBrowser);
        // Look-alike sign-in paths are not sign-in pages.
        assert_eq!(d(Some(PLAT_HOME), "https://app.vistainterface.com/loginx"), ToBrowser);
        assert_eq!(d(Some(PLAT_HOME), "https://app.vistainterface.com/authx/y"), ToBrowser);
        assert_eq!(d(Some(PLAT_HOME), "https://app.vistainterface.com/admin/companies"), ToBrowser);
        assert_eq!(d(Some(PLAT_HOME), "https://app.vistainterface.com/login/../dashboard"), ToBrowser);
        assert_eq!(d(Some(PLAT_HOME), "https://app.vistainterface.com/login/%2e%2e/dashboard"), ToBrowser);
        // Other VISTA hosts are other sites.
        assert_eq!(d(Some(PLAT_HOME), "https://admin.vistainterface.com/"), ToBrowser);
        assert_eq!(d(Some(PLAT_HOME), "https://vistainterface.com/"), ToBrowser);
        assert_eq!(d(Some(PLAT_HOME), "https://status.vistainterface.com/"), ToBrowser);
    }

    #[test]
    fn post_login_dump_on_the_interface_dashboard_restarts_platform() {
        let dash = "https://app.vistainterface.com/dashboard";
        assert_eq!(d(Some(LOGIN), dash), ReloadPlatform);
        assert_eq!(d(Some("https://app.vistainterface.com/login?redirect=x"), dash), ReloadPlatform);
        assert_eq!(d(Some(LOGIN), "https://app.vistainterface.com/dashboard/tasks?x=1"), ReloadPlatform);
        assert_eq!(d(Some(LOGIN), "https://app.vistainterface.com/dashboard/"), ReloadPlatform);
        assert_eq!(d(Some("https://app.vistainterface.com/set-password"), dash), ReloadPlatform);
        assert_eq!(d(Some("https://app.vistainterface.com/auth/callback?code=1"), dash), ReloadPlatform);
        // Only from a sign-in page: from Platform it is just a link.
        assert_eq!(d(Some(PLAT_HOME), dash), ToBrowser);
        assert_eq!(d(None, dash), ToBrowser);
        // Only the dashboard: anything else from the login page is a link.
        assert_eq!(d(Some(LOGIN), "https://app.vistainterface.com/get-started"), ToBrowser);
        assert_eq!(d(Some(LOGIN), "https://app.vistainterface.com/dashboardx"), ToBrowser);
        // A look-alike "login" page as current never triggers it.
        assert_eq!(d(Some("https://app.vistainterface.com.evil.io/login"), dash), ToBrowser);
        assert_eq!(d(Some("http://app.vistainterface.com/login"), dash), ToBrowser);
    }

    #[test]
    fn look_alikes_and_downgrades_are_denied() {
        for t in [
            "https://platform.vistainterface.com.evil.io/manage/x",
            "https://evilplatform.vistainterface.com/",
            "https://platform-vistainterface.com/",
            "https://platform.vistainterface.co/",
            "https://platform.vistainterface.com@evil.io/",
            "https://user@platform.vistainterface.com/",
            "https://platform.vistainterface.com:8443/",
            "https://app.vistainterface.com.evil.io/login",
            "https://app.vistainterface.com:444/login",
            "https://evil.io/login",
            "https://evil.io/?u=https://platform.vistainterface.com/",
            "https://checkout.stripe.com.evil.io/",
            "https://www.facebook.com.evil.io/v25.0/dialog/oauth",
            "https://evil.my.connect.aws.evil.io/",
        ] {
            assert_eq!(d(Some(PLAT_HOME), t), ToBrowser, "{t}");
        }
        // http: never in the tab, Platform's own host included.
        assert_eq!(d(Some(PLAT_HOME), "http://platform.vistainterface.com/"), ToBrowser);
        assert_eq!(d(Some(PLAT_HOME), "http://app.vistainterface.com/login"), ToBrowser);
    }

    #[test]
    fn connect_auth_hosts_are_allowed() {
        for t in [
            "https://vista.my.connect.aws/ccp-v2",
            "https://vista.awsapps.com/connect/login",
            "https://signin.aws.amazon.com/federation?Action=login",
            "https://us-east-1.signin.aws.amazon.com/oauth",
            "https://vista.auth.us-east-1.amazoncognito.com/login",
        ] {
            assert_eq!(d(Some(MANAGE), t), Allow, "{t}");
        }
        // S3 and other AWS endpoints are files, not sign-in.
        assert_eq!(d(Some(MANAGE), "https://bucket.s3.amazonaws.com/file.pdf"), ToBrowser);
        assert_eq!(d(Some(MANAGE), "https://my.connect.aws/"), ToBrowser);
    }

    #[test]
    fn stripe_flows_are_allowed() {
        // Payments -> Connect Stripe (Account Link) and back.
        let pay = format!("{MANAGE}/payments");
        assert_eq!(d(Some(pay.as_str()), "https://connect.stripe.com/setup/e/acct_123/AbC"), Allow);
        assert_eq!(d(Some(pay.as_str()), "https://connect.stripe.com/d/setup/s/_Abc/xyz"), Allow);
        assert_eq!(d(Some(pay.as_str()), "https://connect.stripe.com/oauth/authorize?client_id=x"), Allow);
        assert_eq!(d(Some(pay.as_str()), "https://checkout.stripe.com/c/pay/cs_test_1"), Allow);
        assert_eq!(d(Some(pay.as_str()), "https://hooks.stripe.com/3d_secure_2/hosted?x=1"), Allow);
        // Inside the flow, Stripe's own pages follow each other.
        let onboarding = "https://connect.stripe.com/setup/e/acct_123/AbC";
        assert_eq!(d(Some(onboarding), "https://dashboard.stripe.com/login?redirect=x"), Allow);
        assert_eq!(d(Some(onboarding), "https://stripe.com/legal"), Allow);
        assert_eq!(
            d(Some(onboarding), &format!("{MANAGE}/payments?status=success")),
            Allow
        );
        // But a Stripe page is not a door to anywhere else.
        assert_eq!(d(Some(onboarding), "https://evil.io/"), ToBrowser);
        assert_eq!(d(Some(onboarding), "https://www.facebook.com/x"), ToBrowser);
        // From Platform, Stripe's dashboard and Express login links are links.
        assert_eq!(d(Some(pay.as_str()), "https://dashboard.stripe.com/"), ToBrowser);
        assert_eq!(d(Some(pay.as_str()), "https://connect.stripe.com/express/acct_1/abc"), ToBrowser);
        assert_eq!(d(Some(pay.as_str()), "https://connect.stripe.com/express"), ToBrowser);
        assert_eq!(d(Some(pay.as_str()), "https://stripe.com/"), ToBrowser);
    }

    #[test]
    fn instagram_connect_is_allowed() {
        let ig = format!("{MANAGE}/marketing/instagram");
        let dialog = "https://www.facebook.com/v25.0/dialog/oauth?client_id=1&redirect_uri=x&state=y";
        // The start route's redirect: during the chain the tab is still on
        // the Instagram page.
        assert_eq!(d(Some(ig.as_str()), dialog), Allow);
        assert_eq!(d(Some(ig.as_str()), "https://www.facebook.com/dialog/oauth?x=1"), Allow);
        assert_eq!(d(Some(ig.as_str()), "https://m.facebook.com/v19.0/dialog/oauth/"), Allow);
        // Facebook's own login / checkpoint pages inside the flow.
        assert_eq!(d(Some(dialog), "https://www.facebook.com/login.php?skip_api_login=1"), Allow);
        assert_eq!(d(Some(dialog), "https://www.facebook.com/checkpoint/?next"), Allow);
        assert_eq!(d(Some(dialog), "https://www.instagram.com/accounts/login/"), Allow);
        assert_eq!(d(Some(dialog), "https://accountscenter.meta.com/"), Allow);
        // And back to Platform's callback.
        assert_eq!(
            d(
                Some(dialog),
                "https://platform.vistainterface.com/api/manage/instagram/connect/callback?code=x&state=y"
            ),
            Allow
        );
        // From Platform, a plain Facebook / Instagram link is a link.
        assert_eq!(d(Some(ig.as_str()), "https://www.facebook.com/lumea.example"), ToBrowser);
        assert_eq!(d(Some(ig.as_str()), "https://www.instagram.com/lumea"), ToBrowser);
        assert_eq!(d(Some(ig.as_str()), "https://www.facebook.com/v25.0/me"), ToBrowser);
        assert_eq!(d(Some(ig.as_str()), "https://www.facebook.com/vx/dialog/oauth"), ToBrowser);
        assert_eq!(d(Some(ig.as_str()), "https://www.facebook.com/dialog/oauthx"), ToBrowser);
        // Stripe and Meta flows don't open doors into each other.
        assert_eq!(d(Some(dialog), "https://dashboard.stripe.com/"), ToBrowser);
    }

    #[test]
    fn other_sites_go_to_the_browser() {
        for t in [
            "https://claude.ai/",
            "https://search.google.com/local/writereview?placeid=x",
            "https://maps.google.com/?q=x",
            "https://somasou.com/",
            "https://accounts.google.com/o/oauth2/auth",
        ] {
            assert_eq!(d(Some(MANAGE), t), ToBrowser, "{t}");
        }
        assert_eq!(d(Some(MANAGE), "mailto:hello@example.com"), ToBrowser);
        assert_eq!(d(Some(MANAGE), "tel:+15555550100"), ToBrowser);
        assert_eq!(d(Some(MANAGE), "sms:+15555550100"), ToBrowser);
        assert_eq!(d(Some(MANAGE), "MAILTO:x@example.com"), ToBrowser);
    }

    #[test]
    fn sentinels_blank_and_dangerous_schemes() {
        assert_eq!(d(Some(MANAGE), "https://vista-desktop.invalid/__close__"), Block);
        assert_eq!(d(Some(MANAGE), "https://vista-desktop.invalid/__restart_app__/tok"), Block);
        assert_eq!(d(Some(MANAGE), "about:blank"), Allow);
        assert_eq!(d(None, "about:blank"), Allow);
        assert_eq!(d(Some(MANAGE), "about:srcdoc"), Block);
        assert_eq!(d(Some(MANAGE), "data:text/html,<h1>x</h1>"), Block);
        assert_eq!(d(Some(MANAGE), "file:///C:/Windows/System32/calc.exe"), Block);
        assert_eq!(d(Some(MANAGE), "javascript:alert(1)"), Block);
        assert_eq!(d(Some(MANAGE), "blob:https://platform.vistainterface.com/1"), Block);
        assert_eq!(d(Some(MANAGE), "ms-settings:privacy"), Block);
        assert_eq!(d(Some(MANAGE), "edge://settings"), Block);
        assert_eq!(d(Some(MANAGE), ""), Block);
        assert_eq!(d(Some(MANAGE), "not a url"), Block);
        assert_eq!(d(Some(MANAGE), "https://"), Block);
    }

    #[test]
    fn a_garbled_current_page_is_treated_as_no_page() {
        assert_eq!(d(Some(""), "https://app.vistainterface.com/dashboard"), ToBrowser);
        assert_eq!(d(Some("garbage"), "https://www.facebook.com/login.php"), ToBrowser);
        assert_eq!(d(Some("garbage"), PLAT_HOME), Allow);
        assert_eq!(d(Some("garbage"), LOGIN), Allow);
    }

    #[test]
    fn parts_cases() {
        let p = parts("https://User@Platform.VistaInterface.com:443/a/b?c#d").unwrap();
        assert_eq!(p.scheme, "https");
        assert_eq!(p.host, "platform.vistainterface.com");
        assert!(p.odd_authority);
        assert_eq!(p.path, "/a/b");
        let p = parts("HTTPS://app.vistainterface.com?x=1").unwrap();
        assert_eq!((p.scheme.as_str(), p.host.as_str(), p.path.as_str()), ("https", "app.vistainterface.com", ""));
        assert!(!p.odd_authority);
        let p = parts("mailto:a@b.c").unwrap();
        assert_eq!((p.scheme.as_str(), p.host.as_str(), p.path.as_str()), ("mailto", "", "a@b.c"));
        assert!(parts("no scheme here").is_none());
        assert!(parts(":x").is_none());
        let p = parts("https://[::1]/x").unwrap();
        assert_eq!(p.host, "[::1]");
        assert!(!p.odd_authority);
    }

    #[test]
    fn host_in_cases() {
        assert!(host_in("stripe.com", "stripe.com"));
        assert!(host_in("connect.stripe.com", "stripe.com"));
        assert!(!host_in("evilstripe.com", "stripe.com"));
        assert!(!host_in(".stripe.com", "stripe.com"));
        assert!(!host_in("stripe.com.evil.io", "stripe.com"));
    }

    #[test]
    fn restart_gap_holds_a_second_restart() {
        let t0 = Instant::now();
        assert!(may_restart_platform(None, t0));
        assert!(!may_restart_platform(Some(t0), t0));
        assert!(!may_restart_platform(Some(t0), t0 + RESTART_GAP - Duration::from_millis(1)));
        assert!(may_restart_platform(Some(t0), t0 + RESTART_GAP));
        // A "last" in the future (clock oddities) never panics; it holds.
        assert!(!may_restart_platform(Some(t0 + Duration::from_secs(5)), t0));
    }

    #[test]
    fn decision_words() {
        assert_eq!(Allow.word(), "allow");
        assert_eq!(ToBrowser.word(), "to-browser");
        assert_eq!(ReloadPlatform.word(), "reload-platform");
        assert_eq!(Block.word(), "block");
    }
}
