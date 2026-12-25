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

    fn any_input_stops(&self) -> bool {
        self.others.any_input_stops()
    }

    fn begin_question(&mut self) {
        self.others.begin_question();
    }

    fn end_question(&mut self) -> bool {
        self.others.end_question()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    struct Fake(Arc<AtomicBool>, bool);

    impl StopMonitor for Fake {
        fn armed(&self) -> Vec<StopChannel> {
            vec![StopChannel::PhysicalInput]
        }
        fn poll(&mut self) -> Option<StopChannel> {
            None
        }
        fn any_input_stops(&self) -> bool {
            self.1 && !self.0.load(Ordering::SeqCst)
        }
        fn begin_question(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
        fn end_question(&mut self) -> bool {
            self.0.store(false, Ordering::SeqCst);
            true
        }
    }

    #[test]
    fn guard_forwards_question_state_and_still_stops_during_a_question() {
        let asking = Arc::new(AtomicBool::new(false));
        let switch = StopSwitch::default();
        let mut guarded = switch.guard(Box::new(Fake(asking.clone(), true)));
        assert!(guarded.any_input_stops());
        guarded.begin_question();
        assert!(asking.load(Ordering::SeqCst));
        assert!(!guarded.any_input_stops());
        assert_eq!(guarded.poll(), None);
        switch.stop();
        assert_eq!(guarded.poll(), Some(StopChannel::User));
        assert!(guarded.end_question());
        assert!(!asking.load(Ordering::SeqCst));
        assert!(guarded.any_input_stops());
    }
}
