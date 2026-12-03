//! Threads and semaphores, as the EE kernel keeps them.
//!
//! The ready thread with the highest priority (the lowest number) runs.
//! Threads of one priority run in the order they became ready, and the one
//! running keeps the CPU until it waits, exits or rotates its queue: there is
//! no time slicing. This is the bookkeeping only. Running each thread on a
//! host stack of its own, and switching to [`Threads::next`], is
//! `crate::fibers`' job.

use super::startup::STACK_RESERVE;
use crate::mem::Memory;
use std::collections::VecDeque;

/// The thread `main` runs in, which the kernel creates before the game starts.
pub const MAIN: u32 = 1;
/// Thread 0 in a call means the calling thread.
const SELF: u32 = 0;
const MAX_THREADS: usize = 256;
const MAX_SEMAS: usize = 256;
const PRIORITIES: u32 = 128;
/// What a failing call returns.
const ERROR: i32 = -1;

/// `ThreadParam`, which `CreateThread` reads, and `ThreadStatus`, which
/// `ReferThreadStatus` fills: the same fields, then the wait.
mod param {
    pub const STATUS: u32 = 0;
    pub const ENTRY: u32 = 4;
    pub const STACK: u32 = 8;
    pub const STACK_SIZE: u32 = 12;
    pub const GP: u32 = 16;
    pub const INIT_PRIORITY: u32 = 20;
    pub const PRIORITY: u32 = 24;
    pub const ATTR: u32 = 28;
    pub const OPTION: u32 = 32;
    pub const WAIT_TYPE: u32 = 36;
    pub const WAIT_ID: u32 = 40;
    pub const WAKEUPS: u32 = 44;
}

/// `SemaParam`, read by `CreateSema` and filled by `ReferSemaStatus`.
mod sema_param {
    pub const COUNT: u32 = 0;
    pub const MAX_COUNT: u32 = 4;
    pub const INIT_COUNT: u32 = 8;
    pub const WAITERS: u32 = 12;
    pub const ATTR: u32 = 16;
    pub const OPTION: u32 = 20;
}

/// `ReferThreadStatus` status bits.
mod status {
    pub const RUN: u32 = 0x01;
    pub const READY: u32 = 0x02;
    pub const WAIT: u32 = 0x04;
    pub const SUSPEND: u32 = 0x08;
    pub const DORMANT: u32 = 0x10;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    /// `SleepThread`, until `WakeupThread`.
    Sleep,
    Sema(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Running, or ready to: in its priority's ready queue.
    Ready,
    Waiting(Wait),
    Suspended,
    /// Waiting and suspended: resuming leaves it waiting.
    WaitingSuspended(Wait),
    /// Created or exited: `StartThread` runs it from its entry.
    Dormant,
}

#[derive(Debug, Clone)]
pub struct Thread {
    pub entry: u32,
    pub stack: u32,
    pub stack_size: u32,
    pub gp: u32,
    init_priority: u32,
    pub priority: u32,
    attr: u32,
    option: u32,
    pub state: State,
    wakeups: u32,
    /// Overrides what the call it waits in returns: -1 when the wait was
    /// cut short (`ReleaseWaitThread`, `DeleteSema`).
    result: Option<i32>,
    /// Counts `StartThread`s: each run starts again from the entry.
    pub run: u32,
    /// `$a0` at the entry.
    pub arg: u32,
}

impl Thread {
    /// `$sp` at the entry: the kernel keeps the top of the stack for itself.
    /// 0 for the main thread, which the startup code gives a stack.
    pub fn stack_pointer(&self) -> u32 {
        if self.stack_size == 0 { 0 } else { self.stack.wrapping_add(self.stack_size) - STACK_RESERVE }
    }
}

#[derive(Debug)]
struct Sema {
    count: i32,
    max_count: i32,
    init_count: i32,
    attr: u32,
    option: u32,
    /// In the order they started waiting, which is the order they wake in.
    waiters: VecDeque<u32>,
}

#[derive(Debug)]
pub struct Threads {
    /// By id; slot 0 is never used.
    threads: Vec<Option<Thread>>,
    /// One queue per priority. The running thread is at the front of its own.
    ready: Vec<VecDeque<u32>>,
    /// Priorities whose queue is not empty, one bit each.
    nonempty: u128,
    current: Option<u32>,
    /// By id; slot 0 is never used.
    semas: Vec<Option<Sema>>,
}

impl Default for Threads {
    /// The main thread, ready at priority 0: the movie player creates its
    /// threads at 0 too and lets them run with `RotateThreadReadyQueue(0)`.
    fn default() -> Self {
        let main = Thread {
            entry: 0,
            stack: 0,
            stack_size: 0,
            gp: 0,
            init_priority: 0,
            priority: 0,
            attr: 0,
            option: 0,
            state: State::Dormant,
            wakeups: 0,
            result: None,
            run: 0,
            arg: 0,
        };
        let mut threads = Threads {
            threads: vec![None, Some(main)],
            ready: vec![VecDeque::new(); PRIORITIES as usize],
            nonempty: 0,
            current: None,
            semas: vec![None],
        };
        threads.start(MAIN, 0);
        threads
    }
}

impl Threads {
    /// The thread that should be running: the first in the most urgent queue.
    pub fn next(&self) -> Option<u32> {
        let priority = self.nonempty.trailing_zeros();
        self.ready.get(priority as usize).and_then(|q| q.front().copied())
    }

    pub fn current(&self) -> Option<u32> {
        self.current
    }

    /// Set by the runtime as it switches threads; `None` while none runs.
    pub fn set_current(&mut self, id: Option<u32>) {
        self.current = id;
    }

    /// The running thread has to give way: it waits, has exited, or another
    /// thread became more urgent.
    pub fn must_switch(&self) -> bool {
        self.current.is_some() && self.next() != self.current
    }

    pub fn get(&self, id: u32) -> Option<&Thread> {
        self.threads.get(id as usize)?.as_ref()
    }

    /// The thread exists and is on the run `run` of it.
    pub fn is_live(&self, id: u32, run: u32) -> bool {
        self.get(id).is_some_and(|t| t.state != State::Dormant && t.run == run)
    }

    /// What the call the thread waited in returns instead, if that changed.
    pub fn take_result(&mut self, id: u32) -> Option<i32> {
        self.get_mut(id)?.result.take()
    }

    pub fn set_main_entry(&mut self, entry: u32) {
        if let Some(main) = self.get_mut(MAIN) {
            main.entry = entry;
        }
    }

    /// The main thread's stack, once the startup code has set it up.
    pub fn set_main_stack(&mut self, gp: u32, stack: u32, stack_size: u32) {
        if let Some(main) = self.get_mut(MAIN) {
            (main.gp, main.stack, main.stack_size) = (gp, stack, stack_size);
        }
    }

    /// Who waits for what, for messages.
    pub fn waits(&self) -> String {
        let waits: Vec<String> = (0..self.threads.len() as u32)
            .filter_map(|id| match self.get(id)?.state {
                State::Waiting(Wait::Sleep) | State::WaitingSuspended(Wait::Sleep) => {
                    Some(format!("thread {id} sleeps"))
                }
                State::Waiting(Wait::Sema(s)) | State::WaitingSuspended(Wait::Sema(s)) => {
                    Some(format!("thread {id} waits for semaphore {s}"))
                }
                _ => None,
            })
            .collect();
        if waits.is_empty() { "no thread is ready".into() } else { waits.join(", ") }
    }

    /// `CreateThread(param)`: returns the new thread's id.
    pub fn create(&mut self, mem: &Memory, param: u32) -> i32 {
        let field = |offset| mem.read32(param + offset);
        let init_priority = field(param::INIT_PRIORITY);
        if init_priority >= PRIORITIES {
            return ERROR;
        }
        let thread = Thread {
            entry: field(param::ENTRY),
            stack: field(param::STACK),
            stack_size: field(param::STACK_SIZE),
            gp: field(param::GP),
            init_priority,
            priority: init_priority,
            attr: field(param::ATTR),
            option: field(param::OPTION),
            state: State::Dormant,
            wakeups: 0,
            result: None,
            run: 0,
            arg: 0,
        };
        insert(&mut self.threads, MAX_THREADS, thread)
    }

    /// `DeleteThread(id)`: only a thread that is not running.
    pub fn delete(&mut self, id: u32) -> i32 {
        let id = self.resolve(id);
        if self.get(id).is_none_or(|t| t.state != State::Dormant) {
            return ERROR;
        }
        self.threads[id as usize] = None;
        id as i32
    }

    /// `StartThread(id, arg)`: runs a dormant thread from its entry.
    pub fn start(&mut self, id: u32, arg: u32) -> i32 {
        let Some(thread) = self.get_mut(id).filter(|t| t.state == State::Dormant) else { return ERROR };
        thread.priority = thread.init_priority;
        thread.wakeups = 0;
        thread.result = None;
        thread.run += 1;
        thread.arg = arg;
        self.make_ready(id);
        id as i32
    }

    /// `ExitThread`, or `ExitDeleteThread` with `delete`; also what happens
    /// when a thread returns from its entry.
    pub fn exit(&mut self, id: u32, delete: bool) {
        let Some(thread) = self.get(id) else { return };
        if thread.state == State::Ready {
            self.unready(id);
        }
        if delete {
            self.threads[id as usize] = None;
        } else if let Some(thread) = self.get_mut(id) {
            thread.state = State::Dormant;
        }
    }

    /// `ExitThread`/`ExitDeleteThread` from the running thread.
    pub fn exit_current(&mut self, delete: bool) -> i32 {
        let Some(id) = self.current else { return ERROR };
        self.exit(id, delete);
        0
    }

    /// `TerminateThread(id)`: stops another thread wherever it is.
    pub fn terminate(&mut self, id: u32) -> i32 {
        let id = self.resolve(id);
        if Some(id) == self.current || self.get(id).is_none_or(|t| t.state == State::Dormant) {
            return ERROR;
        }
        self.stop_waiting(id);
        self.exit(id, false);
        id as i32
    }

    /// `ChangeThreadPriority(id, priority)`: returns the old priority. A
    /// ready thread goes to the back of its new priority's queue.
    pub fn change_priority(&mut self, id: u32, priority: u32) -> i32 {
        let id = self.resolve(id);
        let Some(thread) = self.get(id).filter(|t| t.state != State::Dormant) else { return ERROR };
        if priority >= PRIORITIES {
            return ERROR;
        }
        let (old, ready) = (thread.priority, thread.state == State::Ready);
        if ready {
            self.unready(id);
        }
        if let Some(thread) = self.get_mut(id) {
            thread.priority = priority;
        }
        if ready {
            self.make_ready(id);
        }
        old as i32
    }

    /// `RotateThreadReadyQueue(priority)`: the first thread of that priority
    /// goes to the back.
    pub fn rotate(&mut self, priority: u32) -> i32 {
        let Some(queue) = self.ready.get_mut(priority as usize) else { return ERROR };
        queue.rotate_left(queue.len().min(1));
        priority as i32
    }

    /// `ReleaseWaitThread(id)`: ends another thread's wait; the call it
    /// waited in returns -1.
    pub fn release_wait(&mut self, id: u32) -> i32 {
        let id = self.resolve(id);
        if self.wait_of(id).is_none() {
            return ERROR;
        }
        self.stop_waiting(id);
        self.wake(id, Some(ERROR));
        id as i32
    }

    /// `GetThreadId()`.
    pub fn id(&self) -> i32 {
        self.current.unwrap_or(0) as i32
    }

    /// `ReferThreadStatus(id, status)`: fills `status` if not null, returns
    /// the status bits.
    pub fn refer(&self, mem: &mut Memory, id: u32, out: u32) -> i32 {
        let id = self.resolve(id);
        let Some(t) = self.get(id) else { return ERROR };
        let (bits, wait) = match t.state {
            State::Ready if Some(id) == self.current => (status::RUN, None),
            State::Ready => (status::READY, None),
            State::Waiting(w) => (status::WAIT, Some(w)),
            State::Suspended => (status::SUSPEND, None),
            State::WaitingSuspended(w) => (status::WAIT | status::SUSPEND, Some(w)),
            State::Dormant => (status::DORMANT, None),
        };
        if out != 0 {
            let (wait_type, wait_id) = match wait {
                None => (0, 0),
                Some(Wait::Sleep) => (1, 0),
                Some(Wait::Sema(s)) => (2, s),
            };
            for (offset, value) in [
                (param::STATUS, bits),
                (param::ENTRY, t.entry),
                (param::STACK, t.stack),
                (param::STACK_SIZE, t.stack_size),
                (param::GP, t.gp),
                (param::INIT_PRIORITY, t.init_priority),
                (param::PRIORITY, t.priority),
                (param::ATTR, t.attr),
                (param::OPTION, t.option),
                (param::WAIT_TYPE, wait_type),
                (param::WAIT_ID, wait_id),
                (param::WAKEUPS, t.wakeups),
            ] {
                mem.write32(out + offset, value);
            }
        }
        bits as i32
    }

    /// `SleepThread()`: uses up a wakeup, or waits for one.
    pub fn sleep(&mut self) -> i32 {
        let Some(id) = self.current else { return ERROR };
        let Some(thread) = self.get_mut(id) else { return ERROR };
        if thread.wakeups > 0 {
            thread.wakeups -= 1;
        } else {
            self.block(id, Wait::Sleep);
        }
        id as i32
    }

    /// `WakeupThread(id)`: wakes a sleeping thread, or saves the wakeup for
    /// its next `SleepThread`.
    pub fn wakeup(&mut self, id: u32) -> i32 {
        if id == SELF || Some(id) == self.current {
            return ERROR;
        }
        match self.get(id).map(|t| t.state) {
            None | Some(State::Dormant) => return ERROR,
            Some(State::Waiting(Wait::Sleep) | State::WaitingSuspended(Wait::Sleep)) => self.wake(id, None),
            Some(_) => {
                if let Some(thread) = self.get_mut(id) {
                    thread.wakeups += 1;
                }
            }
        }
        id as i32
    }

    /// `CancelWakeupThread(id)`: returns the saved wakeups, now none.
    pub fn cancel_wakeup(&mut self, id: u32) -> i32 {
        let id = self.resolve(id);
        self.get_mut(id).map_or(ERROR, |t| std::mem::take(&mut t.wakeups) as i32)
    }

    /// `SuspendThread(id)`: another thread stops until `ResumeThread`.
    pub fn suspend(&mut self, id: u32) -> i32 {
        let id = self.resolve(id);
        if Some(id) == self.current {
            return ERROR;
        }
        match self.get(id).map(|t| t.state) {
            Some(State::Ready) => {
                self.unready(id);
                self.set_state(id, State::Suspended);
            }
            Some(State::Waiting(w)) => self.set_state(id, State::WaitingSuspended(w)),
            _ => return ERROR,
        }
        id as i32
    }

    /// `ResumeThread(id)`.
    pub fn resume(&mut self, id: u32) -> i32 {
        let id = self.resolve(id);
        match self.get(id).map(|t| t.state) {
            Some(State::Suspended) => self.make_ready(id),
            Some(State::WaitingSuspended(w)) => self.set_state(id, State::Waiting(w)),
            _ => return ERROR,
        }
        id as i32
    }

    /// `CreateSema(param)`: returns the new semaphore's id.
    pub fn create_sema(&mut self, mem: &Memory, param: u32) -> i32 {
        let field = |offset| mem.read32(param + offset);
        let init_count = field(sema_param::INIT_COUNT) as i32;
        let sema = Sema {
            count: init_count,
            max_count: field(sema_param::MAX_COUNT) as i32,
            init_count,
            attr: field(sema_param::ATTR),
            option: field(sema_param::OPTION),
            waiters: VecDeque::new(),
        };
        insert(&mut self.semas, MAX_SEMAS, sema)
    }

    /// `DeleteSema(id)`: the threads waiting for it wake, their wait failed.
    pub fn delete_sema(&mut self, id: u32) -> i32 {
        let Some(sema) = self.semas.get_mut(id as usize).and_then(Option::take) else { return ERROR };
        for waiter in sema.waiters {
            self.wake(waiter, Some(ERROR));
        }
        id as i32
    }

    /// `SignalSema(id)`: wakes the first waiting thread, or counts one up.
    pub fn signal_sema(&mut self, id: u32) -> i32 {
        let Some(sema) = self.sema_mut(id) else { return ERROR };
        match sema.waiters.pop_front() {
            Some(waiter) => self.wake(waiter, None),
            None => sema.count += 1,
        }
        id as i32
    }

    /// `WaitSema(id)`: counts one down, waiting first if the count is 0.
    pub fn wait_sema(&mut self, id: u32) -> i32 {
        let Some(current) = self.current else { return ERROR };
        let Some(sema) = self.sema_mut(id) else { return ERROR };
        if sema.count > 0 {
            sema.count -= 1;
        } else {
            sema.waiters.push_back(current);
            self.block(current, Wait::Sema(id));
        }
        id as i32
    }

    /// `PollSema(id)`: counts one down if it can; never waits.
    pub fn poll_sema(&mut self, id: u32) -> i32 {
        match self.sema_mut(id) {
            Some(sema) if sema.count > 0 => {
                sema.count -= 1;
                id as i32
            }
            _ => ERROR,
        }
    }

    /// `ReferSemaStatus(id, param)`.
    pub fn refer_sema(&self, mem: &mut Memory, id: u32, out: u32) -> i32 {
        let Some(sema) = self.semas.get(id as usize).and_then(Option::as_ref) else { return ERROR };
        for (offset, value) in [
            (sema_param::COUNT, sema.count as u32),
            (sema_param::MAX_COUNT, sema.max_count as u32),
            (sema_param::INIT_COUNT, sema.init_count as u32),
            (sema_param::WAITERS, sema.waiters.len() as u32),
            (sema_param::ATTR, sema.attr),
            (sema_param::OPTION, sema.option),
        ] {
            mem.write32(out + offset, value);
        }
        id as i32
    }

    fn resolve(&self, id: u32) -> u32 {
        if id == SELF { self.current.unwrap_or(SELF) } else { id }
    }

    fn get_mut(&mut self, id: u32) -> Option<&mut Thread> {
        self.threads.get_mut(id as usize)?.as_mut()
    }

    fn sema_mut(&mut self, id: u32) -> Option<&mut Sema> {
        self.semas.get_mut(id as usize)?.as_mut()
    }

    fn set_state(&mut self, id: u32, state: State) {
        if let Some(thread) = self.get_mut(id) {
            thread.state = state;
        }
    }

    fn wait_of(&self, id: u32) -> Option<Wait> {
        match self.get(id)?.state {
            State::Waiting(w) | State::WaitingSuspended(w) => Some(w),
            _ => None,
        }
    }

    fn make_ready(&mut self, id: u32) {
        let Some(thread) = self.get_mut(id) else { return };
        thread.state = State::Ready;
        let priority = thread.priority;
        self.ready[priority as usize].push_back(id);
        self.nonempty |= 1 << priority;
    }

    fn unready(&mut self, id: u32) {
        let Some(priority) = self.get(id).map(|t| t.priority) else { return };
        let queue = &mut self.ready[priority as usize];
        queue.retain(|&t| t != id);
        if queue.is_empty() {
            self.nonempty &= !(1 << priority);
        }
    }

    fn block(&mut self, id: u32, wait: Wait) {
        self.unready(id);
        self.set_state(id, State::Waiting(wait));
    }

    /// Ends a wait: the thread is ready again, or stays suspended.
    fn wake(&mut self, id: u32, result: Option<i32>) {
        match self.get(id).map(|t| t.state) {
            Some(State::Waiting(_)) => self.make_ready(id),
            Some(State::WaitingSuspended(_)) => self.set_state(id, State::Suspended),
            _ => return,
        }
        if let Some(thread) = self.get_mut(id) {
            thread.result = result;
        }
    }

    /// Takes a waiting thread off its semaphore's list.
    fn stop_waiting(&mut self, id: u32) {
        if let Some(Wait::Sema(s)) = self.wait_of(id)
            && let Some(sema) = self.sema_mut(s)
        {
            sema.waiters.retain(|&t| t != id);
        }
    }
}

/// Puts `item` in the first free slot from 1: returns its id, or -1 if all
/// `max` are taken.
fn insert<T>(slots: &mut Vec<Option<T>>, max: usize, item: T) -> i32 {
    match slots.iter().skip(1).position(Option::is_none) {
        Some(i) => {
            slots[i + 1] = Some(item);
            i as i32 + 1
        }
        None if slots.len() < max => {
            slots.push(Some(item));
            slots.len() as i32 - 1
        }
        None => ERROR,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARAM: u32 = 0x1000;
    const STATUS: u32 = 0x2000;

    /// The main thread running, as the runtime leaves it.
    fn threads() -> (Threads, Memory) {
        let mut t = Threads::default();
        t.set_current(t.next());
        (t, Memory::new())
    }

    /// What the runtime does when the kernel says another thread should run.
    fn switch(t: &mut Threads) {
        let next = t.next();
        t.set_current(next);
    }

    fn create(t: &mut Threads, mem: &mut Memory, entry: u32, priority: u32) -> u32 {
        mem.write32(PARAM + param::ENTRY, entry);
        mem.write32(PARAM + param::STACK, 0x0100_0000);
        mem.write32(PARAM + param::STACK_SIZE, 0x800);
        mem.write32(PARAM + param::GP, 0x0036_0B70);
        mem.write32(PARAM + param::INIT_PRIORITY, priority);
        let id = t.create(mem, PARAM);
        assert!(id > 0, "CreateThread failed");
        id as u32
    }

    fn sema(t: &mut Threads, mem: &mut Memory, init: u32) -> u32 {
        mem.write32(PARAM + sema_param::INIT_COUNT, init);
        mem.write32(PARAM + sema_param::MAX_COUNT, 1);
        let id = t.create_sema(mem, PARAM);
        assert!(id > 0, "CreateSema failed");
        id as u32
    }

    #[test]
    fn main_runs_first() {
        let (t, _) = threads();
        assert_eq!(t.current(), Some(MAIN));
        assert_eq!(t.id(), MAIN as i32);
        assert!(!t.must_switch());
    }

    /// The movie player's threads: as urgent as `main`, so they wait for
    /// `main` to rotate the queue.
    #[test]
    fn same_priority_threads_take_turns_when_the_queue_rotates() {
        let (mut t, mut mem) = threads();
        let a = create(&mut t, &mut mem, 0x001C_5798, 0);
        let b = create(&mut t, &mut mem, 0x001C_8B48, 0);
        assert_eq!((a, b), (2, 3));
        assert_eq!(t.start(a, 0), a as i32);
        assert_eq!(t.start(b, 0x0034_D068), b as i32);
        assert!(!t.must_switch());

        let mut order = vec![];
        for _ in 0..4 {
            assert_eq!(t.rotate(0), 0);
            assert!(t.must_switch());
            switch(&mut t);
            order.push(t.current().unwrap());
        }
        assert_eq!(order, [a, b, MAIN, a]);
        assert_eq!(t.get(b).unwrap().arg, 0x0034_D068);
        assert_eq!(t.get(b).unwrap().stack_pointer(), 0x0100_0800 - STACK_RESERVE);
    }

    #[test]
    fn a_more_urgent_thread_runs_at_once() {
        let (mut t, mut mem) = threads();
        t.change_priority(SELF, 10);
        let urgent = create(&mut t, &mut mem, 0x0010_0000, 5);
        let lazy = create(&mut t, &mut mem, 0x0010_0100, 20);
        t.start(lazy, 0);
        assert!(!t.must_switch());
        t.start(urgent, 0);
        assert_eq!(t.next(), Some(urgent));
        switch(&mut t);

        // It exits: main is next, the less urgent thread after.
        t.exit_current(false);
        switch(&mut t);
        assert_eq!(t.current(), Some(MAIN));
        assert_eq!(t.get(urgent).unwrap().state, State::Dormant);
        assert_eq!(t.change_priority(SELF, 30), 10);
        assert_eq!(t.next(), Some(lazy));
    }

    #[test]
    fn a_thread_starts_again_on_a_new_run() {
        let (mut t, mut mem) = threads();
        let id = create(&mut t, &mut mem, 0x0010_0000, 0);
        assert_eq!(t.start(id, 1), id as i32);
        assert_eq!(t.start(id, 1), ERROR, "already running");
        let run = t.get(id).unwrap().run;
        assert!(t.is_live(id, run));

        assert_eq!(t.terminate(id), id as i32);
        assert!(!t.is_live(id, run));
        assert_eq!(t.terminate(id), ERROR, "already dormant");
        assert_eq!(t.start(id, 2), id as i32);
        assert!(t.is_live(id, run + 1));

        assert_eq!(t.delete(id), ERROR, "not dormant");
        t.terminate(id);
        assert_eq!(t.delete(id), id as i32);
        assert!(t.get(id).is_none());
        assert_eq!(create(&mut t, &mut mem, 0x0010_0000, 0), id, "the id is free again");
    }

    #[test]
    fn the_running_thread_cannot_be_terminated_or_deleted() {
        let (mut t, _) = threads();
        assert_eq!(t.terminate(SELF), ERROR);
        assert_eq!(t.terminate(MAIN), ERROR);
        assert_eq!(t.delete(MAIN), ERROR);
        assert_eq!(t.start(99, 0), ERROR);
    }

    #[test]
    fn waiting_for_a_semaphore() {
        let (mut t, mut mem) = threads();
        let s = sema(&mut t, &mut mem, 1);
        let other = create(&mut t, &mut mem, 0x0010_0000, 0);
        t.start(other, 0);

        assert_eq!(t.wait_sema(s), s as i32);
        assert!(!t.must_switch(), "the count was 1");
        assert_eq!(t.poll_sema(s), ERROR);
        assert_eq!(t.wait_sema(s), s as i32);
        assert!(t.must_switch());
        switch(&mut t);
        assert_eq!(t.current(), Some(other));
        assert_eq!(t.refer(&mut mem, MAIN, STATUS), status::WAIT as i32);
        assert_eq!((mem.read32(STATUS + param::WAIT_TYPE), mem.read32(STATUS + param::WAIT_ID)), (2, s));

        // A signal hands the count straight to the waiting thread.
        assert_eq!(t.signal_sema(s), s as i32);
        assert_eq!(t.get(MAIN).unwrap().state, State::Ready);
        assert_eq!(t.take_result(MAIN), None);
        assert_eq!(t.poll_sema(s), ERROR);
        t.signal_sema(s);
        assert_eq!(t.poll_sema(s), s as i32);
        assert_eq!(t.wait_sema(99), ERROR);
    }

    #[test]
    fn a_wait_cut_short_fails() {
        let (mut t, mut mem) = threads();
        let s = sema(&mut t, &mut mem, 0);
        let a = create(&mut t, &mut mem, 0x0010_0000, 0);
        let b = create(&mut t, &mut mem, 0x0010_0100, 0);
        t.start(a, 0);
        t.start(b, 0);
        t.rotate(0);
        switch(&mut t);
        t.wait_sema(s);
        switch(&mut t);
        t.wait_sema(s);
        switch(&mut t);
        assert_eq!(t.current(), Some(MAIN));

        assert_eq!(t.release_wait(a), a as i32);
        assert_eq!(t.take_result(a), Some(ERROR));
        assert_eq!(t.release_wait(a), ERROR, "not waiting");
        assert_eq!(t.delete_sema(s), s as i32);
        assert_eq!(t.take_result(b), Some(ERROR));
        assert_eq!(t.signal_sema(s), ERROR, "deleted");
        assert_eq!(t.get(b).unwrap().state, State::Ready);
    }

    #[test]
    fn terminating_a_waiting_thread_takes_it_off_the_semaphore() {
        let (mut t, mut mem) = threads();
        let s = sema(&mut t, &mut mem, 0);
        let a = create(&mut t, &mut mem, 0x0010_0000, 0);
        t.start(a, 0);
        t.rotate(0);
        switch(&mut t);
        t.wait_sema(s);
        switch(&mut t);

        t.terminate(a);
        t.refer_sema(&mut mem, s, STATUS);
        assert_eq!(mem.read32(STATUS + sema_param::WAITERS), 0);
        t.signal_sema(s);
        assert_eq!(t.poll_sema(s), s as i32, "the signal was counted");
    }

    #[test]
    fn sleep_and_wakeup() {
        let (mut t, mut mem) = threads();
        let a = create(&mut t, &mut mem, 0x0010_0000, 0);
        t.start(a, 0);
        assert_eq!(t.wakeup(a), a as i32);
        assert_eq!(t.wakeup(a), a as i32);
        assert_eq!(t.wakeup(SELF), ERROR);
        assert_eq!(t.wakeup(MAIN), ERROR, "the caller itself");
        assert_eq!(t.cancel_wakeup(a), 2);

        t.rotate(0);
        switch(&mut t);
        assert_eq!(t.sleep(), a as i32);
        switch(&mut t);
        assert_eq!(t.refer(&mut mem, a, 0), status::WAIT as i32);
        t.wakeup(a);
        assert_eq!(t.refer(&mut mem, a, 0), status::READY as i32);

        // A saved wakeup lets the next sleep return at once.
        t.wakeup(a);
        t.rotate(0);
        switch(&mut t);
        t.sleep();
        assert!(!t.must_switch());
    }

    #[test]
    fn suspend_and_resume() {
        let (mut t, mut mem) = threads();
        let s = sema(&mut t, &mut mem, 0);
        let a = create(&mut t, &mut mem, 0x0010_0000, 0);
        t.start(a, 0);
        assert_eq!(t.suspend(SELF), ERROR);
        assert_eq!(t.suspend(a), a as i32);
        assert_eq!(t.refer(&mut mem, a, 0), status::SUSPEND as i32);
        t.rotate(0);
        assert!(!t.must_switch(), "a suspended thread is not ready");
        assert_eq!(t.resume(a), a as i32);
        assert_eq!(t.resume(a), ERROR);

        t.rotate(0);
        switch(&mut t);
        t.wait_sema(s);
        switch(&mut t);
        t.suspend(a);
        assert_eq!(t.refer(&mut mem, a, 0), (status::WAIT | status::SUSPEND) as i32);
        t.signal_sema(s);
        assert_eq!(t.get(a).unwrap().state, State::Suspended, "woken, still suspended");
        t.resume(a);
        assert_eq!(t.get(a).unwrap().state, State::Ready);
    }

    #[test]
    fn thread_status() {
        let (mut t, mut mem) = threads();
        let a = create(&mut t, &mut mem, 0x001C_5798, 7);
        assert_eq!(t.refer(&mut mem, a, STATUS), status::DORMANT as i32);
        assert_eq!(t.refer(&mut mem, SELF, STATUS), status::RUN as i32);
        t.start(a, 0);
        assert_eq!(t.refer(&mut mem, a, STATUS), status::READY as i32);
        let fields: Vec<u32> = (0..12).map(|i| mem.read32(STATUS + 4 * i)).collect();
        assert_eq!(fields, [status::READY, 0x001C_5798, 0x0100_0000, 0x800, 0x0036_0B70, 7, 7, 0, 0, 0, 0, 0]);
        assert_eq!(t.refer(&mut mem, 50, STATUS), ERROR);
    }

    #[test]
    fn semaphore_status() {
        let (mut t, mut mem) = threads();
        mem.write32(PARAM + sema_param::ATTR, 3);
        mem.write32(PARAM + sema_param::OPTION, 0x55);
        let s = sema(&mut t, &mut mem, 2);
        t.wait_sema(s);
        t.refer_sema(&mut mem, s, STATUS);
        let fields: Vec<u32> = (0..6).map(|i| mem.read32(STATUS + 4 * i)).collect();
        assert_eq!(fields, [1, 1, 2, 0, 3, 0x55]);
    }

    #[test]
    fn bad_priorities() {
        let (mut t, mut mem) = threads();
        mem.write32(PARAM + param::INIT_PRIORITY, 128);
        assert_eq!(t.create(&mem, PARAM), ERROR);
        assert_eq!(t.change_priority(SELF, 128), ERROR);
        assert_eq!(t.rotate(128), ERROR);
    }
}
