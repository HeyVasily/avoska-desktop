//! Desktop client for a running Syncthing: the application lives in this library so that the
//! tests can use the same code as the binary.

#[cfg(target_os = "linux")]
pub mod autostart;
pub mod changes;
pub mod client;
pub mod display;
pub mod edit;
pub mod events;
pub mod local;
pub mod locate;
pub mod place;
pub mod problem;
pub mod qr;
pub mod selection;
pub mod shell;
pub mod state;
pub mod statelog;
pub mod tree;
pub mod types;
pub mod ui;
pub mod worker;

/// Code generated from `ui/app.slint`.
pub mod gen_ui {
    slint::include_modules!();
}
