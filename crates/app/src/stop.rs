//! Stop, Cancel and Esc in the overlay, as a kill switch the safety gate obeys.

use kite_core::os::{StopChannel, StopMonitor};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// One run's stop button. Every run gets a new one and it never resets, so a late press
/// cannot reach the next run and a stopped run cannot come back.
#[derive(Clone, Default)]
pub struct StopSwitch(Arc<AtomicBool>);

impl StopSwitch {
    pub fn stop(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Add this switch to a run's other kill switches.
    pub fn guard(&self, others: Box<dyn StopMonitor>) -> Box<dyn StopMonitor> {
        Box::new(Guarded {
            switch: self.clone(),
            others,
        })
    }
}

struct Guarded {
    switch: StopSwitch,
    others: Box<dyn StopMonitor>,
}

impl StopMonitor for Guarded {
    /// Only the others: a button in Kite's own window must not be what lets Drive start.
    fn armed(&self) -> Vec<StopChannel> {
        self.others.armed()
    }

    fn poll(&mut self) -> Option<StopChannel> {
        if self.switch.0.load(Ordering::SeqCst) {
            return Some(StopChannel::User);
        }
        self.others.poll()
    }
}
