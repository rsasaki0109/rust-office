//! Browser viewer for rust-office documents (Writer / Calc / Impress).
//!
//! Built for `wasm32-unknown-unknown` and published to GitHub Pages; see
//! `crates/office-web/README.md`. A native binary (`rust-office-viewer`) runs the
//! same viewer on the desktop for quick local checks.

mod viewer;

pub use viewer::{install_cjk_font, Inbox, IncomingFile, ViewerApp, ACCEPTED_EXTENSIONS};

#[cfg(target_arch = "wasm32")]
mod web;
