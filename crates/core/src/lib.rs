//! OS-neutral core of Kite: coordinates, annotations, the ScreenGraph, the action
//! model, and the [`safety::SafetyGate`] every side effect must pass through.

pub mod action;
pub mod annotation;
pub mod coords;
pub mod desktop;
pub mod fakes;
pub mod landing;
pub mod os;
pub mod safety;
pub mod screen_graph;
pub mod session;
