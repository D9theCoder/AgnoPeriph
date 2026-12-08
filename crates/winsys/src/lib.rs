//! Safe wrappers over the few Win32 calls `AgnoPeriph` needs.
//!
//! This is the only crate in the workspace allowed to use `unsafe`. Each module covers
//! one Windows facility and exposes a safe API, so every other crate can keep
//! `#![forbid(unsafe_code)]`.

pub mod foreground;
pub mod hid_changes;
pub mod instance;
pub mod processes;
