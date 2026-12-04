//! IOP RAM handed out in blocks, as sysmem does: to modules, thread stacks,
//! the modules' own `AllocSysMemory` and the game's IOP heap.

use std::collections::BTreeMap;

/// Blocks start and end on this.
const UNIT: u32 = 256;

#[derive(Debug)]
pub struct Heap {
    start: u32,
    end: u32,
    /// Blocks in use: start, size.
    used: BTreeMap<u32, u32>,
}

/// Where `alloc` puts a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Lowest,
    Highest,
    At(u32),
}

impl Heap {
    pub fn new(start: u32, end: u32) -> Heap {
        Heap { start, end, used: BTreeMap::new() }
    }

    /// The free ranges, lowest first.
    fn gaps(&self) -> Vec<(u32, u32)> {
        let mut gaps = Vec::new();
        let mut at = self.start;
        for (&s, &size) in &self.used {
            if s > at {
                gaps.push((at, s));
            }
            at = at.max(s + size);
        }
        if at < self.end {
            gaps.push((at, self.end));
        }
        gaps
    }

    /// A block of `size` bytes whose start is a multiple of `align` (at
    /// least 256), or None if there is no room.
    pub fn alloc(&mut self, place: Place, size: u32, align: u32) -> Option<u32> {
        let align = align.max(UNIT);
        let size = size.max(1).next_multiple_of(UNIT);
        let fits = |&(from, to): &(u32, u32)| -> Option<u32> {
            let s = match place {
                Place::Highest => to.checked_sub(size)? / align * align,
                Place::At(a) => a,
                Place::Lowest => from.next_multiple_of(align),
            };
            (s >= from && s.checked_add(size)? <= to && s % align == 0).then_some(s)
        };
        let gaps = self.gaps();
        let start = match place {
            Place::Highest => gaps.iter().rev().find_map(fits),
            _ => gaps.iter().find_map(fits),
        }?;
        self.used.insert(start, size);
        Some(start)
    }

    /// Frees the block starting at `addr`; false if there is none.
    pub fn free(&mut self, addr: u32) -> bool {
        self.used.remove(&addr).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_from_either_end_or_at_an_address() {
        let mut h = Heap::new(0x1000, 0x10000);
        assert_eq!(h.alloc(Place::Lowest, 10, 0), Some(0x1000));
        assert_eq!(h.alloc(Place::Lowest, 0x100, 0), Some(0x1100));
        assert_eq!(h.alloc(Place::Highest, 0x300, 0), Some(0xFD00));
        assert_eq!(h.alloc(Place::At(0x8000), 0x100, 0), Some(0x8000));
        assert_eq!(h.alloc(Place::At(0x8080), 0x100, 0), None, "taken");
        assert_eq!(h.alloc(Place::Lowest, 0x100, 0x4000), Some(0x4000));
        assert!(h.free(0x1100));
        assert!(!h.free(0x1100));
        assert_eq!(h.alloc(Place::Lowest, 0x100, 0), Some(0x1100), "freed space is used again");
        assert_eq!(h.alloc(Place::Lowest, 0x10000, 0), None);
        assert_eq!(h.alloc(Place::Lowest, 0xFD00 - 0x8100, 0), Some(0x8100), "the largest gap");
    }
}
