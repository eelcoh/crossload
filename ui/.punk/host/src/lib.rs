//! Compiled punk TUI (`../../src/Main.punk`) exposed as a Rust library for crossload.

use ambit_caps::Clock;

/// Creates the app. It has no direct filesystem or network authority: the Rust host implements
/// [`Commands`] to scan the library in pages and read copy history.
pub fn init(clock: impl Clock) -> punk_tui::App {
    punk_tui::App::new(punk_tui::NoFolder, clock)
}

// The typed `Commands` trait and `WithCommands` extension generated from `punk.toml` (ADR 0028).
include!(concat!(env!("OUT_DIR"), "/commands.rs"));
