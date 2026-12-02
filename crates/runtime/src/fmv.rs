//! Cutscenes (.PSS files: Sony's MPEG-2 video + audio container).
//!
//! The game decodes them with libmpeg/libipu on the IPU. Instead, the game's
//! playback function gets hooked (see `[[hook]]` in the config) and the file
//! is played with ffmpeg, so the IPU never needs emulating.
