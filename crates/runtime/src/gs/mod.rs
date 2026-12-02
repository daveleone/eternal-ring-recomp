//! Graphics Synthesizer, rendered with wgpu.
//!
//! Only what Eternal Ring actually draws gets implemented: find out which
//! primitives, texture formats, blend modes and framebuffer tricks it uses from
//! GS dumps taken in PCSX2. Widescreen and higher internal resolution come
//! from here once the basics render correctly.
