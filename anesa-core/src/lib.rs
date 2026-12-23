//! Shared Rust backend core extracted from Anesa.
//!
//! This crate is free of Tauri dependencies. It exposes a [`Core`] facade that
//! owns settings, networking and the torrent backend, plus transport adapters:
//!
//! * [`jni_bridge`] (feature `jni`) for Android's `AnesaCore.java`.
//! * `anesa-sidecar` binary (feature `sidecar`) for the Electron desktop shell.
//!
//! License: BUSL-1.1 (see `LICENSE`).

#[macro_use]
mod macros;

pub mod core;
pub mod discover;
pub mod events;
pub mod matching;
#[cfg(feature = "jni")]
pub mod jni_bridge;
pub mod net;
pub mod security;
pub mod settings;
pub mod torrent;

pub use crate::core::{Core, CoreConfig, CoreEvent};
