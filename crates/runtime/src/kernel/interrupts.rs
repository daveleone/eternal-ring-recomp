//! Interrupt handlers the game registers: by INTC cause (vsync, timers,
//! VIF/GIF...) and by DMA channel. Only registered for now; calling them
//! comes with interrupt delivery.

/// INTC causes and DMA channels are both numbered below this.
const SOURCES: u32 = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handler {
    pub id: i32,
    /// The INTC cause or DMA channel.
    pub source: u32,
    pub func: u32,
    /// Passed to the handler (the `Add...Handler2` variant; else whatever was in `$a3`).
    pub arg: u32,
}

/// The handlers of one controller (INTC or DMAC).
#[derive(Debug, Default)]
pub struct Handlers {
    /// In the order they were added.
    pub list: Vec<Handler>,
    /// Sources whose interrupt is enabled, one bit each.
    pub enabled: u32,
    next_id: i32,
}

impl Handlers {
    /// `Add...Handler(source, func, next, arg)`: returns the handler's id, or
    /// -1 for a source that does not exist.
    ///
    /// `next` picks the handler's place among those of the same source; the
    /// order is kept as added until interrupts are delivered.
    pub fn add(&mut self, source: u32, func: u32, _next: u32, arg: u32) -> i32 {
        if source >= SOURCES {
            return -1;
        }
        self.next_id += 1;
        self.list.push(Handler { id: self.next_id, source, func, arg });
        self.next_id
    }

    /// `Remove...Handler(source, id)`: returns the id, or -1 if there was no such handler.
    pub fn remove(&mut self, source: u32, id: i32) -> i32 {
        let before = self.list.len();
        self.list.retain(|h| !(h.source == source && h.id == id));
        if self.list.len() < before { id } else { -1 }
    }

    /// `_Enable...(source)`: returns 1 if the interrupt was disabled before, else 0.
    pub fn enable(&mut self, source: u32) -> i32 {
        self.set(source, true)
    }

    /// `_Disable...(source)`: returns 1 if the interrupt was enabled before, else 0.
    pub fn disable(&mut self, source: u32) -> i32 {
        self.set(source, false)
    }

    pub fn is_enabled(&self, source: u32) -> bool {
        source < SOURCES && self.enabled & (1 << source) != 0
    }

    fn set(&mut self, source: u32, on: bool) -> i32 {
        if source >= SOURCES || self.is_enabled(source) == on {
            return 0;
        }
        self.enabled ^= 1 << source;
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_and_remove() {
        let mut h = Handlers::default();
        let a = h.add(5, 0x0010_0000, 0, 7);
        let b = h.add(5, 0x0010_0100, 0, 0);
        assert!(a > 0 && b > 0 && a != b);
        assert_eq!(h.add(16, 0x0010_0000, 0, 0), -1, "no such source");

        assert_eq!(h.remove(5, a), a);
        assert_eq!(h.remove(5, a), -1, "already removed");
        assert_eq!(h.remove(6, b), -1, "wrong source");
        assert_eq!(h.list, [Handler { id: b, source: 5, func: 0x0010_0100, arg: 0 }]);
    }

    #[test]
    fn enable_and_disable_report_a_change() {
        let mut h = Handlers::default();
        assert_eq!(h.enable(2), 1);
        assert_eq!(h.enable(2), 0);
        assert!(h.is_enabled(2) && !h.is_enabled(3));
        assert_eq!(h.disable(2), 1);
        assert_eq!(h.disable(2), 0);
        assert_eq!(h.enable(16), 0, "no such source");
    }
}
