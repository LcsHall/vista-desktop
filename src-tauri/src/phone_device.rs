//! "Use this computer as a desk phone" (phone by device, owner-approved mockup 2026-12-09).
//!
//! Platform registers this computer as a desk phone (POST /api/manage/voice/devices) and gets a key back ONCE;
//! the page hands it to this app, which keeps it in `phone-device.json` in the app's local data folder (this
//! Windows user only). Every top-level Platform page then finds it at `window.__VISTA_DEVICE__.token`, with the
//! computer's name, and the Phone page trades it for an HttpOnly cookie (POST /api/manage/voice/device-session):
//! calls then ring this computer for whoever is signed in to Platform here.
//!
//! The key reaches the shell through a window.open sentinel carrying this launch's restart token (see
//! lib.rs restart_bridge_script), accepted only from the Platform tab or a Phone tab on the Platform origin, so
//! no embedded third-party frame can set or clear it. It never goes into a URL that leaves this machine: the
//! sentinel host is `.invalid` and decide_new_window swallows it.
//!
//! Pure parts (std only) are unit-tested here; lib.rs does the Tauri glue.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const FILE_NAME: &str = "phone-device.json";

/// The sentinel the page opens: `<SENTINEL><launch token>/<device key | "clear">`.
pub const SENTINEL: &str = "https://vista-desktop.invalid/__phone_device__/";

/// Platform's key shape (lib/voice/phoneDeviceServer isDeviceToken): 43–128 base64url characters.
pub fn is_device_token(s: &str) -> bool {
    (43..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// What a sentinel asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    Set(String),
    Clear,
}

/// `rest` = the URL after SENTINEL. None unless it carries `launch_token` and a valid key or "clear".
pub fn parse(rest: &str, launch_token: &str) -> Option<Request> {
    let (token, value) = rest.split_once('/')?;
    if token != launch_token || launch_token.is_empty() {
        return None;
    }
    let value = value.trim_end_matches('/');
    if value == "clear" {
        return Some(Request::Clear);
    }
    is_device_token(value).then(|| Request::Set(value.to_string()))
}

/// This computer's name, for the suggested label ("DELRAY-FRONTDESK"): letters, digits, '.', '-', '_' only,
/// at most 63 characters; empty when unknown.
pub fn hostname() -> String {
    let raw = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    clean_hostname(&raw)
}

pub fn clean_hostname(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(63)
        .collect()
}

/// The stored key, read once at start and replaced when the page sets or clears it.
static CURRENT: Mutex<Option<String>> = Mutex::new(None);

pub fn current() -> Option<String> {
    CURRENT.lock().ok().and_then(|g| g.clone())
}

fn file(dir: &Path) -> PathBuf {
    dir.join(FILE_NAME)
}

/// Reads the stored key into memory (a missing or bad file = none).
pub fn load(dir: &Path) {
    let token = std::fs::read_to_string(file(dir))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get("token").and_then(|t| t.as_str()).map(str::to_string))
        .filter(|t| is_device_token(t));
    if let Ok(mut g) = CURRENT.lock() {
        *g = token;
    }
}

/// Stores (Set) or forgets (Clear) the key, on disk and in memory. Err = the file could not be written.
pub fn apply(dir: &Path, req: Request) -> std::io::Result<()> {
    match req {
        Request::Set(token) => {
            std::fs::create_dir_all(dir)?;
            std::fs::write(file(dir), serde_json::json!({ "token": token }).to_string())?;
            if let Ok(mut g) = CURRENT.lock() {
                *g = Some(token);
            }
        }
        Request::Clear => {
            match std::fs::remove_file(file(dir)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            if let Ok(mut g) = CURRENT.lock() {
                *g = None;
            }
        }
    }
    Ok(())
}

/// A JS string literal for a value already limited to safe characters (key, hostname, launch token).
fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

/// `window.__VISTA_DEVICE__`, defined ONLY in a top-level document on the Platform origin (bridge scripts run
/// in every frame). `token` is null until this computer is a desk phone; `setToken(key)` / `clear()` hand a new
/// key to the shell, which keeps it for every later page and launch.
pub fn bridge_script(platform_host: &str, launch_token: &str, token: Option<&str>, hostname: &str) -> String {
    format!(
        "(function () {{\n  if (window.top !== window || location.origin !== 'https://{host}') return;\n  var launch = {launch};\n  var state = {{ token: {token}, hostname: {hostname} }};\n  window.__VISTA_DEVICE__ = {{\n    get token() {{ return state.token; }},\n    hostname: state.hostname,\n    setToken: function (key) {{\n      if (typeof key !== 'string' || !/^[A-Za-z0-9_-]{{43,128}}$/.test(key)) return false;\n      state.token = key;\n      window.open('{sentinel}' + launch + '/' + key);\n      return true;\n    }},\n    clear: function () {{\n      state.token = null;\n      window.open('{sentinel}' + launch + '/clear');\n    }}\n  }};\n}})();",
        host = platform_host,
        launch = js_str(launch_token),
        token = token.map(js_str).unwrap_or_else(|| "null".to_string()),
        hostname = js_str(hostname),
        sentinel = SENTINEL,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQ"; // 43

    #[test]
    fn key_shape_matches_platform() {
        assert!(is_device_token(KEY));
        assert!(!is_device_token(&KEY[..42]));
        assert!(!is_device_token(&"a".repeat(129)));
        assert!(!is_device_token(&format!("{}=", &KEY[..42])));
    }

    #[test]
    fn parse_needs_this_launchs_token() {
        assert_eq!(parse(&format!("tok/{KEY}"), "tok"), Some(Request::Set(KEY.to_string())));
        assert_eq!(parse("tok/clear", "tok"), Some(Request::Clear));
        assert_eq!(parse(&format!("other/{KEY}"), "tok"), None);
        assert_eq!(parse("tok/short", "tok"), None);
        assert_eq!(parse(&format!("/{KEY}"), ""), None);
        assert_eq!(parse(KEY, "tok"), None);
    }

    #[test]
    fn hostname_is_cleaned() {
        assert_eq!(clean_hostname("DELRAY-FRONTDESK"), "DELRAY-FRONTDESK");
        assert_eq!(clean_hostname("a'b\"c<d>"), "abcd");
        assert_eq!(clean_hostname(&"x".repeat(80)).len(), 63);
    }

    #[test]
    fn set_load_clear_round_trip() {
        let dir = std::env::temp_dir().join(format!("vista-phone-device-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        apply(&dir, Request::Set(KEY.to_string())).unwrap();
        assert_eq!(current().as_deref(), Some(KEY));
        if let Ok(mut g) = CURRENT.lock() {
            *g = None;
        }
        load(&dir);
        assert_eq!(current().as_deref(), Some(KEY));
        apply(&dir, Request::Clear).unwrap();
        assert_eq!(current(), None);
        load(&dir);
        assert_eq!(current(), None);
        apply(&dir, Request::Clear).unwrap(); // already gone: fine
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn script_is_top_level_platform_only_and_quotes_values() {
        let s = bridge_script("app.example.test", "tok", Some(KEY), "DESK-1");
        assert!(s.contains("window.top !== window || location.origin !== 'https://app.example.test'"));
        assert!(s.contains(&format!("token: \"{KEY}\"")));
        assert!(s.contains("hostname: \"DESK-1\""));
        assert!(bridge_script("h", "tok", None, "").contains("token: null"));
    }
}
