use super::*;

#[derive(Default)]
pub(super) struct PresentDiag {
    window_start: Option<Instant>,
    pub(super) replay: u32,
    pub(super) fallback: u32,
    pub(super) base60: u32,
}

impl PresentDiag {
    pub(super) fn maybe_report(&mut self, now: Instant, limit: FpsLimit, vsync: bool, mode: wgpu::PresentMode) {
        if !runtime::interp::debug_enabled() {
            return;
        }
        let start = *self.window_start.get_or_insert(now);
        if now.saturating_duration_since(start) < Duration::from_secs(1) {
            return;
        }
        eprintln!(
            "[interp] present: replay={} fallback={} base60={} limit={} vsync={} mode={:?}",
            self.replay,
            self.fallback,
            self.base60,
            limit.label(),
            vsync,
            mode,
        );
        self.window_start = Some(now);
        self.replay = 0;
        self.fallback = 0;
        self.base60 = 0;
    }
}

#[derive(Default)]
pub(super) struct Navigation {
    last: u16,
    repeat_at: Option<Instant>,
}
impl Navigation {
    pub(super) fn poll(&mut self, state: runtime::sif::pad::State, now: Instant) -> u16 {
        use runtime::sif::pad::button::*;

        let [_, _, x, y] = state.sticks;
        let mut buttons = state.buttons;
        if x.abs_diff(128) > y.abs_diff(128) {
            if x < 64 {
                buttons |= LEFT
            } else if x > 192 {
                buttons |= RIGHT
            }
        } else if y < 64 {
            buttons |= UP
        } else if y > 192 {
            buttons |= DOWN
        }
        let mut newly = buttons & !self.last;
        let nav = buttons & (UP | DOWN | LEFT | RIGHT);

        if nav == 0 {
            self.repeat_at = None
        } else if newly & nav != 0 || self.repeat_at.is_none() {
            self.repeat_at = Some(now + Duration::from_millis(380))
        } else if self.repeat_at.is_some_and(|t| t <= now) {
            newly |= nav;
            self.repeat_at = Some(now + Duration::from_millis(85));
        }
        self.last = buttons;

        newly
    }
}
#[test]
fn repeat_only_navigation() {
    use runtime::sif::pad::{State, button::*};
    let mut nav = Navigation::default();
    let start = Instant::now();
    let mut pad = State { buttons: CROSS | UP, ..Default::default() };
    assert_eq!(nav.poll(pad, start), CROSS | UP);
    assert_eq!(nav.poll(pad, start + Duration::from_millis(300)), 0);
    assert_eq!(nav.poll(pad, start + Duration::from_millis(380)), UP);
    assert_eq!(nav.poll(pad, start + Duration::from_millis(465)), UP);
    pad.buttons = 0;
    pad.sticks[2] = 255;
    assert_eq!(nav.poll(pad, start + Duration::from_millis(475)), RIGHT);
}
