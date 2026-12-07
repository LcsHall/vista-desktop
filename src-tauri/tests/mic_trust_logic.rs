//! Runs the microphone trust rule's unit tests (src/mic_trust.rs, the
//! `#[cfg(test)] mod tests` at its bottom) in a test binary of their own. The
//! file is included by path and uses only std, so this binary links nothing of
//! Tauri or WebView2:
//!
//!     cargo test --locked --manifest-path src-tauri/Cargo.toml --test mic_trust_logic
#![allow(dead_code)]

#[path = "../src/mic_trust.rs"]
mod mic_trust;
