//! Shared backend and web assets for the BDInfo desktop shell.
//!
//! `bdinfo-tauri` embeds `assets/` and exposes [`state::App`] through Tauri
//! commands. There is a single front end and no network layer.

pub mod json;
pub mod state;
