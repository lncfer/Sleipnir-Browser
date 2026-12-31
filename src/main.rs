#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#![cfg_attr(not(windows), allow(dead_code))]

mod blocker;
mod storage;
mod tabs;
mod vault;
#[cfg(windows)]
mod app;
#[cfg(windows)]
mod menu;
#[cfg(windows)]
mod webview;
#[cfg(windows)]
mod window;

#[cfg(windows)]
fn main() {
    if let Err(e) = window::run() {
        window::show_error(&e);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Sleipnir solo funciona en Windows.");
}
