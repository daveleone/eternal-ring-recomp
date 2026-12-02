//! VIF0/VIF1: unpack DMA data into VU memory and start VU programs.
//!
//! VIF1 feeds VU1, which runs the game's 4 graphics microprograms and sends
//! the resulting primitives to the GS through PATH1. Commands to support
//! first: UNPACK, STCYCL, STMOD, STROW/STCOL, MSCAL/MSCNT, FLUSH*, DIRECT.
