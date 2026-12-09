//! Runs the desk-phone key rules' unit tests (src/phone_device.rs, the `#[cfg(test)] mod tests` at its bottom)
//! in a test binary of their own. The file is included by path and uses only std and serde_json, so this binary
//! links nothing of Tauri or WebView2:
//!
//!     cargo test --locked --manifest-path src-tauri/Cargo.toml --test phone_device_logic
//!
//! The CI test build and the release run exactly that before the build.
#![allow(dead_code)]

#[path = "../src/phone_device.rs"]
mod phone_device;
