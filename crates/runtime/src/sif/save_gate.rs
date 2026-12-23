//! Keeps the process from ending in the middle of a save. The game writes one
//! over many frames and several files, and its thread cannot be stopped
//! cleanly, so the window waits here before it exits.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// A save is over once the card has been left alone this long: the game does
/// a few calls per frame while it saves.
const QUIET: Duration = Duration::from_millis(500);
/// The longest an exit waits.
const MAX_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, Default)]
pub(super) struct Activity {
    /// A file is open for writing.
    pub writing: bool,
    pub last_use: Option<Instant>,
}

#[derive(Debug, Default)]
pub struct SaveGate(Mutex<Activity>);

impl SaveGate {
    /// Held during each memory card call.
    pub(super) fn enter(&self) -> MutexGuard<'_, Activity> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for a save in progress, then blocks the card for good. Only for
    /// a process about to exit: the game's next memory card call never returns.
    pub fn close(&self) {
        self.close_within(QUIET, MAX_WAIT);
    }

    fn close_within(&self, quiet: Duration, max_wait: Duration) {
        let deadline = Instant::now() + max_wait;
        loop {
            let activity = self.enter();
            let settled = !activity.writing && activity.last_use.is_none_or(|t| t.elapsed() >= quiet);
            if settled || Instant::now() >= deadline {
                if !settled {
                    eprintln!("[mc] exiting although the game is still using the memory card");
                }
                std::mem::forget(activity);
                return;
            }
            drop(activity);
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn an_idle_card_closes_at_once_and_stays_closed() {
        let gate = SaveGate::default();
        gate.close_within(LONG, LONG);
        assert!(gate.0.try_lock().is_err());
    }

    #[test]
    fn waits_for_the_file_being_written() {
        let gate = Arc::new(SaveGate::default());
        gate.enter().writing = true;
        let game = gate.clone();
        let started = Instant::now();
        let save = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            *game.enter() = Activity { writing: false, last_use: Some(Instant::now()) };
        });
        gate.close_within(Duration::from_millis(50), LONG);
        assert!(started.elapsed() >= Duration::from_millis(100), "the write, then the quiet time");
        save.join().unwrap();
    }

    #[test]
    fn gives_up_on_a_file_never_closed() {
        let gate = SaveGate::default();
        gate.enter().writing = true;
        gate.close_within(Duration::ZERO, Duration::from_millis(20));
        assert!(gate.0.try_lock().is_err());
    }
}
