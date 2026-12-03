//! DMA controller (registers at 0x1000_8000..0x1000_F000).
//!
//! The game moves almost everything through DMA: display lists to VIF1/GIF,
//! data to and from the IOP over SIF, and video to the IPU. Channels the
//! game uses (to confirm while tracing): VIF0 (0), VIF1 (1), GIF (2),
//! IPU_FROM/IPU_TO (3/4), SIF0/SIF1 (5/6), SPR_FROM/SPR_TO (8/9).
//!
//! Transfers run instantly when started; the game should not depend on DMA
//! timing, and if it does that will show up as a specific bug to fix.

const CHANNELS: [&str; 10] =
    ["VIF0", "VIF1", "GIF", "IPU_FROM", "IPU_TO", "SIF0", "SIF1", "SIF2", "SPR_FROM", "SPR_TO"];

pub fn channel_name(channel: u32) -> &'static str {
    CHANNELS.get(channel as usize).copied().unwrap_or("unknown")
}
