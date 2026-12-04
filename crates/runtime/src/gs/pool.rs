//! Threads that stay around to draw, so that a batch of primitives does not
//! pay for starting them.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

/// A job for every thread at once: called with each thread's number.
type Job = dyn Fn(u32) + Sync;

pub struct Pool {
    shared: Arc<Shared>,
    /// Threads besides the caller.
    workers: u32,
    /// One caller at a time.
    busy: Mutex<()>,
}

#[derive(Default)]
struct Shared {
    slot: Mutex<Slot>,
    start: Condvar,
    finish: Condvar,
}

#[derive(Default)]
struct Slot {
    job: Option<JobPtr>,
    round: u64,
    running: u32,
    panicked: bool,
}

#[derive(Clone, Copy)]
struct JobPtr(*const Job);

// SAFETY: `run` keeps the job alive until every thread has finished with it.
unsafe impl Send for JobPtr {}

impl Pool {
    /// The pool for drawing: as many threads as the machine has, leaving one
    /// for the rest of the game, and no more than 8 in all.
    pub fn get() -> &'static Pool {
        static POOL: OnceLock<Pool> = OnceLock::new();
        POOL.get_or_init(|| {
            let threads = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
            Pool::new(threads.saturating_sub(1).clamp(1, 8))
        })
    }

    fn new(threads: u32) -> Self {
        let shared = Arc::new(Shared::default());
        for index in 1..threads {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name(format!("draw {index}"))
                .spawn(move || work(&shared, index))
                .expect("starting a drawing thread");
        }
        Pool { shared, workers: threads - 1, busy: Mutex::new(()) }
    }

    /// Calls `job` on every thread, numbered from 0 (this one), and returns
    /// when all have finished.
    pub fn run(&self, job: &(dyn Fn(u32) + Sync)) {
        let _busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        if self.workers > 0 {
            // SAFETY: only the lifetime is erased; the threads are done with
            // the job before this function returns.
            let ptr = JobPtr(unsafe { std::mem::transmute::<*const (dyn Fn(u32) + Sync + '_), *const Job>(job) });
            let mut slot = self.shared.slot.lock().unwrap();
            slot.job = Some(ptr);
            slot.round += 1;
            slot.running = self.workers;
            drop(slot);
            self.shared.start.notify_all();
        }
        let mine = catch_unwind(AssertUnwindSafe(|| job(0)));
        let mut slot = self.shared.slot.lock().unwrap();
        while slot.running > 0 {
            slot = self.shared.finish.wait(slot).unwrap();
        }
        slot.job = None;
        let panicked = std::mem::take(&mut slot.panicked);
        drop(slot);
        if let Err(e) = mine {
            resume_unwind(e);
        }
        assert!(!panicked, "a drawing thread panicked");
    }
}

fn work(shared: &Shared, index: u32) {
    let mut seen = 0;
    loop {
        let mut slot = shared.slot.lock().unwrap();
        while slot.round == seen {
            slot = shared.start.wait(slot).unwrap();
        }
        seen = slot.round;
        let job = slot.job.expect("a job for the round");
        drop(slot);
        // SAFETY: `run` waits for this thread before the job goes away.
        let ok = catch_unwind(AssertUnwindSafe(|| unsafe { (*job.0)(index) })).is_ok();
        let mut slot = shared.slot.lock().unwrap();
        slot.panicked |= !ok;
        slot.running -= 1;
        if slot.running == 0 {
            shared.finish.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn every_thread_runs_the_job_once() {
        let pool = Pool::new(4);
        let seen = [const { AtomicU32::new(0) }; 4];
        for _ in 0..100 {
            pool.run(&|i| {
                seen[i as usize].fetch_add(1, Ordering::Relaxed);
            });
        }
        assert_eq!(seen.map(|s| s.into_inner()), [100; 4]);
    }
}
