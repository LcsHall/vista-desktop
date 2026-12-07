//! Which pages may use the microphone without a prompt (v0.3.9).
//!
//! attach_mic_handler (lib.rs) auto-allows WebView2 microphone requests from
//! VISTA Platform and the Amazon Connect softphone. Until 0.3.9 it tested the
//! raw address with `starts_with("https://platform.vistainterface.com")` and
//! `contains(".my.connect.aws")` / `contains(".awsapps.com")`, so a look-alike
//! host (`platform.vistainterface.com.evil.example`) or any page with those
//! words in its path or query passed. This rule reads the real host instead.
//!
//! Plain string in, yes/no out: no Tauri, no WebView2, std only, so it runs
//! under `cargo test` through `src-tauri/tests/mic_trust_logic.rs`, which
//! includes this file by path. Panic safety (runs inside a WebView2 callback):
//! no indexing into strings.

/// VISTA Platform (same string as lib.rs PLATFORM_HOST).
pub const PLATFORM_HOST: &str = "platform.vistainterface.com";
/// Amazon Connect softphone hosts: `<instance>.my.connect.aws` and the older
/// `<alias>.awsapps.com`. A leading dot, so only real subdomains match.
const CONNECT_SUFFIXES: [&str; 2] = [".my.connect.aws", ".awsapps.com"];

/// The lower-cased host of an `https://` address, or None. Rejects any other
/// scheme, user info (`https://platform.vistainterface.com@evil.example`),
/// and an empty host. A port, if any, is dropped.
pub fn https_host(uri: &str) -> Option<String> {
    let rest = strip_prefix_ignore_case(uri.trim(), "https://")?;
    let end = rest.find(|c| c == '/' || c == '?' || c == '#' || c == '\\').unwrap_or(rest.len());
    let authority = rest.get(..end)?;
    if authority.contains('@') {
        return None;
    }
    let host = match authority.rfind(':') {
        // IPv6 literals are never trusted, so a bracket means "not ours".
        Some(i) if !authority.contains('[') => authority.get(..i)?,
        _ => authority,
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

/// May this page use the microphone without asking? VISTA Platform, or an
/// Amazon Connect softphone host, over https only.
pub fn mic_trusted(uri: &str) -> bool {
    let Some(host) = https_host(uri) else { return false };
    host == PLATFORM_HOST
        || CONNECT_SUFFIXES
            .iter()
            .any(|s| host.len() > s.len() && host.ends_with(s))
}

fn strip_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        s.get(prefix.len()..)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_and_connect_are_trusted() {
        assert!(mic_trusted("https://platform.vistainterface.com/manage/abc/phone"));
        assert!(mic_trusted("https://platform.vistainterface.com"));
        assert!(mic_trusted("https://Platform.VistaInterface.com:443/x"));
        assert!(mic_trusted("https://vista-prod.my.connect.aws/ccp-v2/softphone"));
        assert!(mic_trusted("https://vista.awsapps.com/connect/ccp-v2"));
    }

    #[test]
    fn look_alike_hosts_are_not() {
        assert!(!mic_trusted("https://platform.vistainterface.com.evil.example/"));
        assert!(!mic_trusted("https://platform.vistainterface.comevil.example/"));
        assert!(!mic_trusted("https://evilplatform.vistainterface.com/"));
        assert!(!mic_trusted("https://platform.vistainterface.com@evil.example/"));
        assert!(!mic_trusted("https://evil.example/?next=x.my.connect.aws"));
        assert!(!mic_trusted("https://evil.example/path/.awsapps.com/"));
        assert!(!mic_trusted("https://my.connect.aws/"));
        assert!(!mic_trusted("https://evil.example#.my.connect.aws"));
        assert!(!mic_trusted("https://evil.example\\.my.connect.aws"));
    }

    #[test]
    fn only_https() {
        assert!(!mic_trusted("http://platform.vistainterface.com/"));
        assert!(!mic_trusted("wss://platform.vistainterface.com/"));
        assert!(!mic_trusted("platform.vistainterface.com"));
        assert!(!mic_trusted(""));
        assert!(!mic_trusted("https://"));
        assert!(!mic_trusted("https://[::1]:443/"));
    }

    #[test]
    fn host_parsing() {
        assert_eq!(https_host("https://A.b.C:8443/p?q#f").as_deref(), Some("a.b.c"));
        assert_eq!(https_host("https://platform.vistainterface.com./x").as_deref(), Some("platform.vistainterface.com"));
        assert_eq!(https_host("https://u@h/"), None);
        // Multi-byte input never panics.
        assert_eq!(https_host("ht"), None);
        assert!(!mic_trusted("https://платформа.example/"));
    }
}
