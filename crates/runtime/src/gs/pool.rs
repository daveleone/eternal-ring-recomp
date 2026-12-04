//! Threads that stay around to draw, so that a batch of primitives does not
//! pay for starting them, and the caller can go on while they draw it.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

/// A job for every thread at once: called with each thread's number.
pub type Job = dyn Fn(u32) + Send + Sync;

pub struct Pool {
    shared: Arc<Shared>,
    workers: u32,
}

#[derive(Default)]
struct Shared {
    slot: Mutex<Slot>,
    start: Condvar,
    finish: Condvar,
}

/// The job the threads are on. They take one at a time, whoever starts it.
#[derive(Default)]
struct Slot {
    job: Option<Arc<Round>>,
    round: u64,
    running: u32,
}

struct Round {
    job: Box<Job>,
    panicked: AtomicBool,
}

impl Round {
    fn call(&self, index: u32) {
        if catch_unwind(AssertUnwindSafe(|| (self.job)(index))).is_err() {
            self.panicked.store(true, Relaxed);
        }
    }
}

/// A job the threads have started, for `Pool::wait`.
#[must_use]
pub struct Running {
    round: Arc<Round>,
    number: u64,
}

impl Pool {
    /// The pool for drawing: as many threads as the machine has, leaving one
    /// for the game and one for the rest, and no more than 8.
    pub fn get() -> &'static Pool {
        static POOL: OnceLock<Pool> = OnceLock::new();
        POOL.get_or_init(|| {
            let threads = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
            Pool::new(threads.saturating_sub(2).min(8))
        })
    }

    fn new(workers: u32) -> Self {
        let shared = Arc::new(Shared::default());
        for index in 1..=workers {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name(format!("draw {index}"))
                .spawn(move || work(&shared, index))
                .expect("starting a drawing thread");
        }
        Pool { shared, workers }
    }

    /// Starts `job` on the pool's threads, numbered from 1, and returns at
    /// once. A job started before, by anyone, is finished first.
    pub fn start(&self, job: Box<Job>) -> Running {
        let round = Arc::new(Round { job, panicked: AtomicBool::new(false) });
        let mut slot = self.shared.slot.lock().unwrap();
        while slot.running > 0 {
            slot = self.shared.finish.wait(slot).unwrap();
        }
        slot.round += 1;
        if self.workers > 0 {
            slot.job = Some(round.clone());
            slot.running = self.workers;
            self.shared.start.notify_all();
        }
        Running { round, number: slot.round }
    }

    /// Calls the job on this thread too, as number 0, and returns when every
    /// thread has finished it.
    pub fn wait(&self, running: Running) {
        running.round.call(0);
        let mut slot = self.shared.slot.lock().unwrap();
        while slot.round == running.number && slot.running > 0 {
            slot = self.shared.finish.wait(slot).unwrap();
        }
        drop(slot);
        assert!(!running.round.panicked.load(Relaxed), "a drawing thread panicked");
    }
}

fn work(shared: &Shared, index: u32) {
    let mut seen = 0;
    loop {
        let round = {
            let mut slot = shared.slot.lock().unwrap();
            while slot.round == seen || slot.job.is_none() {
                slot = shared.start.wait(slot).unwrap();
            }
            seen = slot.round;
            slot.job.clone().expect("a job for the round")
        };
        round.call(index);
        // Let go of the job before it counts as finished, so that whoever
        // waits for it gets back what it holds.
        drop(round);
        let mut slot = shared.slot.lock().unwrap();
        slot.running -= 1;
        if slot.running == 0 {
            slot.job = None;
            shared.finish.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[test]
    fn every_thread_runs_the_job_once() {
        let pool = Pool::new(3);
        let seen = Arc::new([const { AtomicU32::new(0) }; 4]);
        for _ in 0..100 {
            let s = seen.clone();
            let running = pool.start(Box::new(move |i| {
                s[i as usize].fetch_add(1, Relaxed);
            }));
            pool.wait(running);
        }
        assert_eq!(seen.each_ref().map(|s| s.load(Relaxed)), [100; 4]);
    }

    #[test]
    fn the_caller_goes_on_while_the_threads_work() {
        let pool = Pool::new(2);
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let done = Arc::new(AtomicU32::new(0));
        let (g, d) = (gate.clone(), done.clone());
        let running = pool.start(Box::new(move |i| {
            if i > 0 {
                let (open, cv) = &*g;
                let _open = cv.wait_while(open.lock().unwrap(), |open| !*open).unwrap();
                d.fetch_add(1, Relaxed);
            }
        }));
        // The threads are held back until the caller lets them go.
        assert_eq!(done.load(Relaxed), 0);
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        pool.wait(running);
        assert_eq!(done.load(Relaxed), 2);
        assert_eq!(Arc::strong_count(&done), 1, "the job is dropped once waited for");
    }

    #[test]
    fn with_no_threads_the_waiting_caller_does_the_job() {
        let pool = Pool::new(0);
        let seen = Arc::new(AtomicU32::new(0));
        let s = seen.clone();
        let running = pool.start(Box::new(move |i| {
            s.fetch_add(i + 1, Relaxed);
        }));
        assert_eq!(seen.load(Relaxed), 0);
        pool.wait(running);
        assert_eq!(seen.load(Relaxed), 1);
    }
}
