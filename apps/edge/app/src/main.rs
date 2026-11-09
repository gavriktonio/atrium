//! The desktop entry point; everything is in the library (`lib.rs`), which
//! Android loads directly.

// No console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    atrium_edge_lib::run();
}
