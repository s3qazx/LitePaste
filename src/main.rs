#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod assets;
mod bridge;
mod history;
mod keyboard;
mod launch;
mod preferences;
mod privacy;
mod scroll_probe;
mod service;
mod skin;
mod widgets;
mod windows;
mod windows_ui;

include!("state.rs");

fn main() -> Result<(), Box<dyn std::error::Error>> {
    launch::run()
}

#[cfg(test)]
mod tests;
