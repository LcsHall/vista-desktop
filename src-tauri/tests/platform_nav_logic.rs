//! Runs the Platform-tab navigation rule's unit tests (src/platform_nav/logic.rs,
//! the `#[cfg(test)] mod tests` at its bottom) in a test binary of their own.
//! The file is included by path and uses only std, so this binary links
//! nothing of Tauri or WebView2 (no app manifest, no window):
//!
//!     cargo test --locked --manifest-path src-tauri/Cargo.toml --test platform_nav_logic
//!
//! The CI test build runs exactly that before the release build.
#![allow(dead_code)]

#[path = "../src/platform_nav/logic.rs"]
mod logic;
