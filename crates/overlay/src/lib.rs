//! Kite's UI: a click-through canvas on every display for guide marks and ink, the
//! floating HUD, and the Settings window.
//!
//! [`OverlayApp`] owns the surfaces and runs on the main thread. The application drives it
//! from any other thread through an [`OverlayController`] and receives what the user asked
//! for as [`UserIntent`]s:
//!
//! ```no_run
//! # fn displays() -> Vec<kite_core::coords::DisplayRect> { vec![] }
//! let config = kite_brain::config::BrainConfig::default();
//! let (app, ui, intents) = kite_overlay::OverlayApp::new(&config, displays());
//! std::thread::spawn(move || {
//!     for intent in intents {
//!         // Run the agent, passing each `RunEvent` to `ui.apply_run_event` and each
//!         // screenshot's snapshot to `ui.see`, then call `ui.end_run`.
//!     }
//!     ui.quit();
//! });
//! app.run()?;
//! # Ok::<(), String>(())
//! ```
//!
//! The overlay never acts on the desktop. Allow, Don't run, Stop and Cancel are intents, and
//! only the application can make them answer or stop the run. Esc reaches the overlay only
//! while one of its surfaces has the keyboard, so the application should bind a global Esc
//! during a run and dispatch [`UiMsg::Escape`].

#![forbid(unsafe_code)]

mod app;
mod canvas;
mod draft;
mod hud;
pub mod scenes;
mod settings;
pub mod state;
mod theme;

pub use app::{Cleared, OverlayApp, OverlayController};
pub use draft::{Field, ProviderKind, SettingsDraft, SttKind};
pub use state::{UiMsg, UiState, UserIntent};

use app::{Hub, lock};
