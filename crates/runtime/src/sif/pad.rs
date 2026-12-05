//! PADMAN, the IOP's controller server: a DualShock 2 in port 0, slot 0, and
//! nothing in the other ports. libpad reads an open port from two 128-byte
//! frames in EE memory and takes the one with the higher count; at every
//! vblank the older one is rewritten as the newer.
//!
//! The two motors the game sets through `scePadSetActAlign` and
//! `scePadSetActDirect` are published on a [`Rumble`] for the host to play.

use super::rpc::{Call, Reply};
use crate::mem::Memory;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};

const OPEN: u32 = 1;
const SET_MAIN_MODE: u32 = 6;
const SET_ACT_DIRECT: u32 = 7;
const SET_ACT_ALIGN: u32 = 8;
const GET_BUTTON_MASK: u32 = 9;
const SET_BUTTON_INFO: u32 = 10;
const SET_VREF_PARAM: u32 = 11;
const GET_PORT_MAX: u32 = 12;
const GET_SLOT_MAX: u32 = 13;
const CLOSE: u32 = 14;
const END: u32 = 15;
const INIT: u32 = 16;
const GET_MODULE_VERSION: u32 = 18;

/// libpad wants at least 0x204.
const VERSION: u32 = 0x204;
/// Every button reports its pressure: what `scePadInfoPressMode` checks for.
const PRESSURE_BUTTONS: u32 = 0x3_FFFF;
/// Where the frames would be in IOP memory. libpad only keeps the address.
const IOP_FRAMES: u32 = 0x000E_0000;

mod packet {
    pub const SIZE: usize = 128;
    pub const COMMAND: usize = 0;
    pub const PORT: usize = 4;
    pub const SLOT: usize = 8;
    /// `scePadSetActAlign` and `scePadSetActDirect`: six bytes after the slot.
    pub const ACT: usize = 12;
    pub const ACT_SIZE: usize = 6;
}

mod frame {
    pub const SIZE: usize = 128;
    /// What the controller sent, from its status byte on.
    pub const DATA: usize = 0;
    /// Four bytes per actuator: function, sub-function, size, current.
    pub const ACTUATORS: usize = 48;
    pub const COMBINATIONS: usize = 64;
    /// The mode types the controller can switch to, 16 bits each.
    pub const MODES: usize = 80;
    pub const COUNT: usize = 88;
    pub const LENGTH: usize = 96;
    /// 1 when the controller has no modes to switch between.
    pub const CONFIG: usize = 100;
    pub const MODE_ID: usize = 101;
    pub const MODE_COUNT: usize = 104;
    pub const MODE_INDEX: usize = 105;
    pub const ACTUATOR_COUNT: usize = 106;
    pub const COMBINATION_COUNT: usize = 107;
    pub const STATE: usize = 112;
    pub const REQUEST: usize = 113;
    /// The Info functions answer only when this is 1.
    pub const INFO: usize = 114;
}

const DISCONNECTED: u8 = 0;
const STABLE: u8 = 6;
const COMPLETE: u8 = 0;

const DIGITAL: u8 = 0x41;
const ANALOG: u8 = 0x73;
const PRESSURE: u8 = 0x79;
/// `DIGITAL >> 4` and `ANALOG >> 4`, the types in the mode table.
const MODE_TYPES: [u16; 2] = [4, 7];
const ACTUATORS: [[u8; 4]; 2] = [[1, 2, 0, 10], [1, 1, 1, 20]];
/// In an alignment, what a byte of `scePadSetActDirect` drives: an index
/// into [`ACTUATORS`], or nothing.
const SMALL_MOTOR: u8 = 0;
const LARGE_MOTOR: u8 = 1;
const UNALIGNED: u8 = 0xFF;
/// The alignment nearly every game asks for: byte 0 the small motor, byte 1
/// the large one. Assumed until the game sets its own, so a game that never
/// calls `scePadSetActAlign` still rumbles.
const DEFAULT_ALIGN: [u8; packet::ACT_SIZE] = [SMALL_MOTOR, LARGE_MOTOR, UNALIGNED, UNALIGNED, UNALIGNED, UNALIGNED];
const COMBINATIONS: [[u8; 4]; 1] = [[2, 0, 1, 0]];

/// Button bits as the controller sends them in data bytes 2 and 3, where a
/// held button reads 0.
pub mod button {
    pub const SELECT: u16 = 1 << 0;
    pub const L3: u16 = 1 << 1;
    pub const R3: u16 = 1 << 2;
    pub const START: u16 = 1 << 3;
    pub const UP: u16 = 1 << 4;
    pub const RIGHT: u16 = 1 << 5;
    pub const DOWN: u16 = 1 << 6;
    pub const LEFT: u16 = 1 << 7;
    pub const L2: u16 = 1 << 8;
    pub const R2: u16 = 1 << 9;
    pub const L1: u16 = 1 << 10;
    pub const R1: u16 = 1 << 11;
    pub const TRIANGLE: u16 = 1 << 12;
    pub const CIRCLE: u16 = 1 << 13;
    pub const CROSS: u16 = 1 << 14;
    pub const SQUARE: u16 = 1 << 15;
}

/// The buttons whose pressure follows the sticks in pressure mode, in order.
pub(crate) const PRESSURE_ORDER: [u16; 12] = {
    use button::*;
    [RIGHT, LEFT, UP, DOWN, TRIANGLE, CIRCLE, CROSS, SQUARE, L1, R1, L2, R2]
};

/// What the player holds: [`button`] bits, and the sticks as right x, right
/// y, left x, left y, where 0 is left or up and 0x80 the middle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub buttons: u16,
    pub sticks: [u8; 4],
}

impl Default for State {
    fn default() -> Self {
        State { buttons: 0, sticks: [0x80; 4] }
    }
}

/// One source of input (a keyboard, a gamepad), set from any thread.
#[derive(Debug)]
pub struct Input(AtomicU64);

impl Default for Input {
    fn default() -> Self {
        Input(AtomicU64::new(pack(State::default())))
    }
}

impl Input {
    pub fn set(&self, state: State) {
        self.0.store(pack(state), Ordering::Relaxed);
    }

    pub fn get(&self) -> State {
        let v = self.0.load(Ordering::Relaxed);
        State { buttons: v as u16, sticks: ((v >> 16) as u32).to_le_bytes() }
    }
}

fn pack(state: State) -> u64 {
    u64::from(state.buttons) | u64::from(u32::from_le_bytes(state.sticks)) << 16
}

/// What the controller's two motors are doing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Motors {
    /// The small, fast motor: only on or off.
    pub small: bool,
    /// The large, slow motor's speed.
    pub large: u8,
}

impl Motors {
    pub const OFF: Motors = Motors { small: false, large: 0 };
}

/// The motors as the game last set them, read from any thread.
#[derive(Debug, Default)]
pub struct Rumble(AtomicU16);

impl Rumble {
    pub fn set(&self, motors: Motors) {
        self.0.store(u16::from(motors.small) << 8 | u16::from(motors.large), Ordering::Relaxed);
    }

    pub fn get(&self) -> Motors {
        let v = self.0.load(Ordering::Relaxed);
        Motors { small: v >> 8 != 0, large: v as u8 }
    }
}

#[derive(Debug, Clone, Copy)]
struct Port {
    port: u32,
    slot: u32,
    frames: u32,
}

#[derive(Debug)]
pub struct Pad {
    open: Vec<Port>,
    /// Frames written so far, the count the newest one carries.
    count: u32,
    analog: bool,
    pressure: bool,
    inputs: Vec<Arc<Input>>,
    muted: Option<Arc<AtomicBool>>,
    /// Which motor each byte of `scePadSetActDirect` drives.
    align: [u8; packet::ACT_SIZE],
    rumble: Arc<Rumble>,
    logged: BTreeSet<u32>,
}

impl Default for Pad {
    fn default() -> Self {
        Pad {
            open: Vec::new(),
            count: 0,
            analog: false,
            pressure: false,
            inputs: Vec::new(),
            muted: None,
            align: DEFAULT_ALIGN,
            rumble: Arc::default(),
            logged: BTreeSet::new(),
        }
    }
}

impl Pad {
    /// Adds a source of input to the controller. Buttons held on any count,
    /// and each stick axis comes from the source that pushes it furthest.
    pub fn connect(&mut self, input: Arc<Input>) {
        self.inputs.push(input);
    }

    /// Reports neutral pad state whenever `flag` is true (e.g. while an overlay
    /// menu is consuming controller input).
    pub fn set_muted(&mut self, flag: Arc<AtomicBool>) {
        self.muted = Some(flag);
    }

    /// Where the motors are reported from now on.
    pub fn set_rumble(&mut self, rumble: Arc<Rumble>) {
        rumble.set(self.rumble.get());
        self.rumble = rumble;
    }

    pub fn call(&mut self, mem: &mut Memory, call: &Call) -> Reply {
        let mut p = mem.read_bytes(call.send, packet::SIZE);
        let word = |p: &[u8], at: usize| u32::from_le_bytes(p[at..at + 4].try_into().unwrap());
        let put = |p: &mut [u8], at: usize, v: u32| p[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let (port, slot) = (word(&p, packet::PORT), word(&p, packet::SLOT));
        let present = u32::from(controller(port, slot));
        match word(&p, packet::COMMAND) {
            GET_MODULE_VERSION => put(&mut p, 12, VERSION),
            INIT | END => {
                self.open.clear();
                self.align = DEFAULT_ALIGN;
                self.rumble.set(Motors::OFF);
                put(&mut p, 12, 1);
            }
            OPEN => {
                let frames = word(&p, 16);
                self.open.retain(|o| (o.port, o.slot) != (port, slot));
                self.open.push(Port { port, slot, frames });
                put(&mut p, 12, 1);
                put(&mut p, 20, IOP_FRAMES + (port * 4 + slot) * 2 * frame::SIZE as u32);
            }
            CLOSE => {
                self.open.retain(|o| (o.port, o.slot) != (port, slot));
                if present != 0 {
                    self.rumble.set(Motors::OFF);
                }
                put(&mut p, 12, 1);
            }
            SET_MAIN_MODE => {
                if present != 0 {
                    self.set_mode(word(&p, 12) == 1, self.pressure);
                }
                put(&mut p, 20, present);
            }
            SET_ACT_ALIGN => {
                if present != 0 {
                    self.align = act(&p);
                }
                put(&mut p, 20, present);
            }
            SET_ACT_DIRECT => {
                if present != 0 {
                    self.rumble.set(motors(self.align, act(&p)));
                }
                put(&mut p, 20, present);
            }
            GET_BUTTON_MASK => put(&mut p, 12, if present != 0 { PRESSURE_BUTTONS } else { 0 }),
            SET_BUTTON_INFO => {
                if present != 0 {
                    self.set_mode(self.analog, word(&p, 12) != 0);
                }
                put(&mut p, 16, present);
            }
            SET_VREF_PARAM => put(&mut p, 28, present),
            GET_PORT_MAX => put(&mut p, 12, 2),
            GET_SLOT_MAX => put(&mut p, 12, 1),
            command => {
                if self.logged.insert(command) {
                    eprintln!("[pad] command {command} not implemented");
                }
                return Reply::Done;
            }
        }
        call.reply(mem, &p);
        Reply::Done
    }

    fn set_mode(&mut self, analog: bool, pressure: bool) {
        if (analog, pressure) != (self.analog, self.pressure) {
            (self.analog, self.pressure) = (analog, pressure);
            eprintln!("[pad] mode 0x{:02X}", self.mode_id());
        }
    }

    fn mode_id(&self) -> u8 {
        match (self.analog, self.pressure) {
            (false, _) => DIGITAL,
            (true, false) => ANALOG,
            (true, true) => PRESSURE,
        }
    }

    pub fn vblank(&mut self, mem: &mut Memory) {
        if self.open.is_empty() {
            return;
        }
        self.count = self.count.wrapping_add(1);
        let held = self.state();
        for o in &self.open {
            let mut f = if controller(o.port, o.slot) { self.frame(held) } else { empty_frame() };
            f[frame::COUNT..frame::COUNT + 4].copy_from_slice(&self.count.to_le_bytes());
            mem.write_bytes(o.frames + (self.count & 1) * frame::SIZE as u32, &f);
        }
    }

    fn state(&self) -> State {
        if self.muted.as_ref().is_some_and(|m| m.load(Ordering::Acquire)) {
            return State::default();
        }
        let mut state = State::default();
        for input in &self.inputs {
            let s = input.get();
            state.buttons |= s.buttons;
            for (axis, v) in state.sticks.iter_mut().zip(s.sticks) {
                if v.abs_diff(0x80) > axis.abs_diff(0x80) {
                    *axis = v;
                }
            }
        }
        state
    }

    fn frame(&self, held: State) -> [u8; frame::SIZE] {
        let mut f = [0; frame::SIZE];
        let data = &mut f[frame::DATA..frame::DATA + 32];
        data[1] = self.mode_id();
        data[2..4].copy_from_slice(&(!held.buttons).to_le_bytes());
        if self.analog {
            data[4..8].copy_from_slice(&held.sticks);
        }
        if self.analog && self.pressure {
            for (byte, &b) in data[8..20].iter_mut().zip(&PRESSURE_ORDER) {
                *byte = if held.buttons & b != 0 { 0xFF } else { 0 };
            }
        }
        for (i, a) in ACTUATORS.iter().enumerate() {
            f[frame::ACTUATORS + 4 * i..][..4].copy_from_slice(a);
        }
        for (i, c) in COMBINATIONS.iter().enumerate() {
            f[frame::COMBINATIONS + 4 * i..][..4].copy_from_slice(c);
        }
        for (i, m) in MODE_TYPES.iter().enumerate() {
            f[frame::MODES + 2 * i..][..2].copy_from_slice(&m.to_le_bytes());
        }
        f[frame::LENGTH..frame::LENGTH + 4].copy_from_slice(&32u32.to_le_bytes());
        f[frame::CONFIG] = 2;
        f[frame::MODE_ID] = self.mode_id();
        f[frame::MODE_COUNT] = MODE_TYPES.len() as u8;
        f[frame::MODE_INDEX] = u8::from(self.analog);
        f[frame::ACTUATOR_COUNT] = ACTUATORS.len() as u8;
        f[frame::COMBINATION_COUNT] = COMBINATIONS.len() as u8;
        f[frame::STATE] = STABLE;
        f[frame::REQUEST] = COMPLETE;
        f[frame::INFO] = 1;
        f
    }
}

fn act(p: &[u8]) -> [u8; packet::ACT_SIZE] {
    p[packet::ACT..packet::ACT + packet::ACT_SIZE].try_into().unwrap()
}

/// The motors as `direct` drives them through `align`. Should two bytes
/// drive the same motor, the stronger wins.
fn motors(align: [u8; packet::ACT_SIZE], direct: [u8; packet::ACT_SIZE]) -> Motors {
    let mut m = Motors::OFF;
    for (&motor, &value) in align.iter().zip(&direct) {
        match motor {
            SMALL_MOTOR => m.small |= value != 0,
            LARGE_MOTOR => m.large = m.large.max(value),
            _ => {}
        }
    }
    m
}

fn controller(port: u32, slot: u32) -> bool {
    (port, slot) == (0, 0)
}

fn empty_frame() -> [u8; frame::SIZE] {
    let mut f = [0; frame::SIZE];
    f[frame::DATA..frame::DATA + 32].fill(0xFF);
    f[frame::STATE] = DISCONNECTED;
    f[frame::REQUEST] = COMPLETE;
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACKET: u32 = 0x0010_0000;
    const FRAMES: u32 = 0x0010_1000;

    fn command(pad: &mut Pad, mem: &mut Memory, words: &[u32]) -> [u32; 8] {
        let mut p = [0u8; packet::SIZE];
        for (i, w) in words.iter().enumerate() {
            p[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
        }
        mem.write_bytes(PACKET, &p);
        let call =
            Call { server: 0x8000_0100, function: 1, send: PACKET, send_size: 128, receive: PACKET, receive_size: 128 };
        assert_eq!(pad.call(mem, &call), Reply::Done);
        std::array::from_fn(|i| mem.read32(PACKET + 4 * i as u32))
    }

    fn open(pad: &mut Pad, mem: &mut Memory, port: u32, slot: u32, frames: u32) {
        let reply = command(pad, mem, &[OPEN, port, slot, 0, frames]);
        assert_eq!(reply[3], 1);
        assert_ne!(reply[5], 0, "libpad keeps the IOP address");
    }

    /// The frame libpad reads: the one with the higher count.
    fn newest(mem: &Memory, frames: u32) -> Vec<u8> {
        let second = mem.read32(frames + 88) < mem.read32(frames + 128 + 88);
        mem.read_bytes(frames + u32::from(second) * 128, 128)
    }

    #[test]
    fn init_reports_a_version_libpad_accepts() {
        let (mut pad, mut mem) = (Pad::default(), Memory::new());
        assert!(command(&mut pad, &mut mem, &[GET_MODULE_VERSION])[3] >= 0x204);
        assert_eq!(command(&mut pad, &mut mem, &[INIT])[3], 1);
        assert_eq!(command(&mut pad, &mut mem, &[GET_PORT_MAX])[3], 2);
        assert_eq!(command(&mut pad, &mut mem, &[GET_SLOT_MAX, 0])[3], 1);
    }

    #[test]
    fn every_vblank_makes_the_other_frame_newest() {
        let (mut pad, mut mem) = (Pad::default(), Memory::new());
        let input = Arc::new(Input::default());
        pad.connect(input.clone());
        open(&mut pad, &mut mem, 0, 0, FRAMES);
        let mut seen = Vec::new();
        for held in [button::START, button::CROSS | button::UP, 0] {
            input.set(State { buttons: held, ..State::default() });
            pad.vblank(&mut mem);
            let f = newest(&mem, FRAMES);
            assert_eq!(&f[..4], &[0, DIGITAL, !held as u8, !(held >> 8) as u8]);
            assert_eq!((f[frame::STATE], f[frame::REQUEST], f[frame::INFO]), (STABLE, COMPLETE, 1));
            assert_eq!(f[frame::LENGTH], 32);
            seen.push(u32::from_le_bytes(f[88..92].try_into().unwrap()));
        }
        assert_eq!(seen, [1, 2, 3]);
        assert_eq!(mem.read32(FRAMES + 88), 2);
        assert_eq!(mem.read32(FRAMES + 128 + 88), 3);
    }

    #[test]
    fn a_busy_request_completes_on_the_next_vblank() {
        let (mut pad, mut mem) = (Pad::default(), Memory::new());
        open(&mut pad, &mut mem, 0, 0, FRAMES);
        pad.vblank(&mut mem);
        // `scePadSetMainMode`: libpad marks the newest frame busy when the call is taken.
        assert_eq!(command(&mut pad, &mut mem, &[SET_MAIN_MODE, 0, 0, 1, 3])[5], 1);
        mem.write8(FRAMES + 128 + 113, 2);
        pad.vblank(&mut mem);
        let f = newest(&mem, FRAMES);
        assert_eq!(f[frame::REQUEST], COMPLETE);
        assert_eq!(f[frame::MODE_ID], ANALOG);
    }

    #[test]
    fn analog_and_pressure_modes() {
        let (mut pad, mut mem) = (Pad::default(), Memory::new());
        let input = Arc::new(Input::default());
        pad.connect(input.clone());
        open(&mut pad, &mut mem, 0, 0, FRAMES);
        input.set(State { buttons: button::CROSS | button::R2, sticks: [0x80, 0x80, 0xFF, 0x00] });

        pad.vblank(&mut mem);
        let f = newest(&mem, FRAMES);
        assert_eq!(f[1], DIGITAL);
        assert_eq!(&f[4..8], &[0; 4], "no sticks in digital mode");
        // `scePadInfoMode`: the current type comes from the mode table.
        let at = frame::MODES + 2 * usize::from(f[frame::MODE_INDEX]);
        assert_eq!(u16::from_le_bytes([f[at], f[at + 1]]), 4);

        command(&mut pad, &mut mem, &[SET_MAIN_MODE, 0, 0, 1, 3]);
        pad.vblank(&mut mem);
        let f = newest(&mem, FRAMES);
        assert_eq!(&f[..8], &[0, ANALOG, 0xFF, 0xBD, 0x80, 0x80, 0xFF, 0x00]);
        let at = frame::MODES + 2 * usize::from(f[frame::MODE_INDEX]);
        assert_eq!(u16::from_le_bytes([f[at], f[at + 1]]), 7);
        assert_eq!(f[frame::ACTUATOR_COUNT], 2);

        // `scePadInfoPressMode`, then `scePadEnterPressMode`.
        assert_eq!(command(&mut pad, &mut mem, &[GET_BUTTON_MASK, 0, 0])[3], 0x3_FFFF);
        assert_eq!(command(&mut pad, &mut mem, &[SET_BUTTON_INFO, 0, 0, 0xFFF])[4], 1);
        pad.vblank(&mut mem);
        let f = newest(&mem, FRAMES);
        assert_eq!(f[1], PRESSURE);
        assert_eq!(&f[8..20], &[0, 0, 0, 0, 0, 0, 0xFF, 0, 0, 0, 0, 0xFF]);

        command(&mut pad, &mut mem, &[SET_BUTTON_INFO, 0, 0, 0]);
        command(&mut pad, &mut mem, &[SET_MAIN_MODE, 0, 0, 0, 0]);
        pad.vblank(&mut mem);
        assert_eq!(newest(&mem, FRAMES)[1], DIGITAL);
    }

    #[test]
    fn other_ports_are_empty() {
        let (mut pad, mut mem) = (Pad::default(), Memory::new());
        open(&mut pad, &mut mem, 1, 0, FRAMES);
        open(&mut pad, &mut mem, 0, 0, FRAMES + 0x100);
        assert_eq!(command(&mut pad, &mut mem, &[SET_MAIN_MODE, 1, 0, 1, 3])[5], 0);
        assert_eq!(command(&mut pad, &mut mem, &[GET_BUTTON_MASK, 1, 0])[3], 0);
        pad.vblank(&mut mem);
        let f = newest(&mem, FRAMES);
        assert_eq!((f[0], f[frame::STATE], f[frame::INFO]), (0xFF, DISCONNECTED, 0));
        assert_eq!(newest(&mem, FRAMES + 0x100)[frame::STATE], STABLE);

        command(&mut pad, &mut mem, &[CLOSE, 0, 0, 0, 1]);
        mem.write_bytes(FRAMES + 0x100, &[0; 256]);
        pad.vblank(&mut mem);
        assert_eq!(mem.read_bytes(FRAMES + 0x100, 256), [0; 256], "closed ports are left alone");
    }

    /// `scePadSetActAlign` or `scePadSetActDirect` on port 0, slot 0: the result word.
    fn send_act(pad: &mut Pad, mem: &mut Memory, cmd: u32, bytes: [u8; 6]) -> u32 {
        let [a, b, c, d, e, f] = bytes;
        let words = [cmd, 0, 0, u32::from_le_bytes([a, b, c, d]), u32::from_le_bytes([e, f, 0, 0])];
        command(pad, mem, &words)[5]
    }

    #[test]
    fn act_direct_drives_the_motors_through_the_default_alignment() {
        let (mut pad, mut mem) = (Pad::default(), Memory::new());
        let rumble = Arc::new(Rumble::default());
        pad.set_rumble(rumble.clone());
        open(&mut pad, &mut mem, 0, 0, FRAMES);
        assert_eq!(rumble.get(), Motors::OFF);
        assert_eq!(send_act(&mut pad, &mut mem, SET_ACT_DIRECT, [1, 0xC0, 0, 0, 0, 0]), 1);
        assert_eq!(rumble.get(), Motors { small: true, large: 0xC0 });
        send_act(&mut pad, &mut mem, SET_ACT_DIRECT, [0, 0xFF, 0x55, 0, 0, 0]);
        assert_eq!(rumble.get(), Motors { small: false, large: 0xFF }, "byte 2 drives nothing");
        send_act(&mut pad, &mut mem, SET_ACT_DIRECT, [0; 6]);
        assert_eq!(rumble.get(), Motors::OFF);
    }

    #[test]
    fn act_align_reorders_and_unmaps_the_motors() {
        let (mut pad, mut mem) = (Pad::default(), Memory::new());
        open(&mut pad, &mut mem, 0, 0, FRAMES);
        assert_eq!(send_act(&mut pad, &mut mem, SET_ACT_ALIGN, [1, 0, 0xFF, 0xFF, 0xFF, 0xFF]), 1);
        send_act(&mut pad, &mut mem, SET_ACT_DIRECT, [0x80, 1, 0, 0, 0, 0]);
        assert_eq!(pad.rumble.get(), Motors { small: true, large: 0x80 });

        send_act(&mut pad, &mut mem, SET_ACT_ALIGN, [0xFF, 0xFF, 0xFF, 0xFF, 0, 1]);
        send_act(&mut pad, &mut mem, SET_ACT_DIRECT, [0xFF, 0xFF, 0, 0, 0xFF, 0x40]);
        assert_eq!(pad.rumble.get(), Motors { small: true, large: 0x40 });
        send_act(&mut pad, &mut mem, SET_ACT_DIRECT, [0xFF, 0xFF, 0xFF, 0xFF, 0, 0]);
        assert_eq!(pad.rumble.get(), Motors::OFF, "unaligned bytes drive nothing");

        send_act(&mut pad, &mut mem, SET_ACT_ALIGN, [0xFF; 6]);
        send_act(&mut pad, &mut mem, SET_ACT_DIRECT, [0xFF; 6]);
        assert_eq!(pad.rumble.get(), Motors::OFF);

        // Two bytes on one motor: the stronger wins.
        send_act(&mut pad, &mut mem, SET_ACT_ALIGN, [1, 1, 0, 0, 0xFF, 0xFF]);
        send_act(&mut pad, &mut mem, SET_ACT_DIRECT, [0x30, 0x90, 0, 1, 0, 0]);
        assert_eq!(pad.rumble.get(), Motors { small: true, large: 0x90 });
    }

    #[test]
    fn act_commands_to_empty_ports_do_nothing() {
        let (mut pad, mut mem) = (Pad::default(), Memory::new());
        open(&mut pad, &mut mem, 1, 0, FRAMES);
        let words = |command, bytes: u32| [command, 1, 0, bytes, 0];
        assert_eq!(command(&mut pad, &mut mem, &words(SET_ACT_ALIGN, 0xFFFF_FF01))[5], 0);
        assert_eq!(command(&mut pad, &mut mem, &words(SET_ACT_DIRECT, 0x0000_FF01))[5], 0);
        assert_eq!(pad.align, DEFAULT_ALIGN);
        assert_eq!(pad.rumble.get(), Motors::OFF);
    }

    #[test]
    fn close_end_and_init_stop_the_motors() {
        let (mut pad, mut mem) = (Pad::default(), Memory::new());
        let on = Motors { small: true, large: 0xFF };
        for stop in [[CLOSE, 0, 0], [END, 0, 0], [INIT, 0, 0]] {
            open(&mut pad, &mut mem, 0, 0, FRAMES);
            send_act(&mut pad, &mut mem, SET_ACT_DIRECT, [1, 0xFF, 0, 0, 0, 0]);
            assert_eq!(pad.rumble.get(), on);
            assert_eq!(command(&mut pad, &mut mem, &stop)[3], 1);
            assert_eq!(pad.rumble.get(), Motors::OFF, "command {}", stop[0]);
        }

        // Closing an empty port leaves the controller alone.
        open(&mut pad, &mut mem, 0, 0, FRAMES);
        send_act(&mut pad, &mut mem, SET_ACT_DIRECT, [1, 0xFF, 0, 0, 0, 0]);
        command(&mut pad, &mut mem, &[CLOSE, 1, 0]);
        assert_eq!(pad.rumble.get(), on);
    }

    #[test]
    fn end_and_init_forget_the_alignment() {
        let (mut pad, mut mem) = (Pad::default(), Memory::new());
        send_act(&mut pad, &mut mem, SET_ACT_ALIGN, [0xFF; 6]);
        command(&mut pad, &mut mem, &[END]);
        assert_eq!(pad.align, DEFAULT_ALIGN);
        send_act(&mut pad, &mut mem, SET_ACT_ALIGN, [1, 0, 0xFF, 0xFF, 0xFF, 0xFF]);
        command(&mut pad, &mut mem, &[INIT]);
        assert_eq!(pad.align, DEFAULT_ALIGN);
    }

    #[test]
    fn a_new_rumble_starts_from_the_current_motors() {
        let (mut pad, mut mem) = (Pad::default(), Memory::new());
        send_act(&mut pad, &mut mem, SET_ACT_DIRECT, [1, 0x20, 0, 0, 0, 0]);
        let rumble = Arc::new(Rumble::default());
        pad.set_rumble(rumble.clone());
        assert_eq!(rumble.get(), Motors { small: true, large: 0x20 });
    }

    #[test]
    fn rumble_round_trips_every_motor_state() {
        let rumble = Rumble::default();
        for small in [false, true] {
            for large in [0, 1, 0x7F, 0xFF] {
                rumble.set(Motors { small, large });
                assert_eq!(rumble.get(), Motors { small, large });
            }
        }
    }

    #[test]
    fn inputs_merge() {
        let mut pad = Pad::default();
        let (keys, gamepad) = (Arc::new(Input::default()), Arc::new(Input::default()));
        pad.connect(keys.clone());
        pad.connect(gamepad.clone());
        keys.set(State { buttons: button::START, ..State::default() });
        gamepad.set(State { buttons: button::CROSS, sticks: [0x80, 0x70, 0x00, 0xFF] });
        assert_eq!(pad.state(), State { buttons: button::START | button::CROSS, sticks: [0x80, 0x70, 0x00, 0xFF] });
        keys.set(State { buttons: 0, sticks: [0xFF, 0x80, 0x90, 0x80] });
        assert_eq!(pad.state().sticks, [0xFF, 0x70, 0x00, 0xFF]);
    }
}
