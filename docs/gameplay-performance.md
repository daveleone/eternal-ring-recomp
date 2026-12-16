# Village rendering benchmark

The release builds used the same local game files, a copy of the same memory card, and the same scripted input. The local capture harness loaded map 70 and placed the player at (8000, -150, 5000) with zero pitch. The camera faced yaw 0 for 12 seconds and then yaw 1.57 for 8 seconds. The harness and game data are local and excluded from the shipping build.

## Measurements

The window was 1280 × 720, with 4× internal resolution, 16:9 aspect, 100% FOV, VSync on and uncapped presentation. The first pair ran the optimized build first. The MSAA pair ran the baseline first. No compilation ran during these comparisons.

Each cell gives the baseline followed by the optimized value. Times are milliseconds per simulation frame, reported as the median of the final six one-second summaries for each view. These are short local samples. Hardware, background load and GPU scheduling affect timings.

| Settings | Yaw | Active work | VU1 | Flush | Draws |
| --- | ---: | ---: | ---: | ---: | ---: |
| AA and AF off | 0 | 10.39 → 9.63 | 4.36 → 3.67 | 1.38 → 1.15 | 4,242 → 1,640 |
| AA and AF off | 1.57 | 11.15 → 10.64 | 4.65 → 3.90 | 1.57 → 1.35 | 4,609 → 1,823 |
| 4× MSAA, 16× AF | 0 | 11.75 → 9.95 | 4.87 → 3.79 | 1.73 → 1.17 | 4,241 → 1,640 |
| 4× MSAA, 16× AF | 1.57 | 12.23 → 10.03 | 5.06 → 3.76 | 1.76 → 1.32 | 4,609 → 1,823 |

## Checking future changes

Build with `cargo build --release -p game` and enable `ER_GS_STATS=1` before launching. Use a fixed save, position and view, let loading finish, and compare consecutive summaries with comparable scene complexity. In the two views above the renderer processed approximately 113,440 and 118,358 logical strip vertices per frame respectively. The shader rejects padding triangles for shorter instances. Hardware vertex invocations can therefore exceed the logical vertex counts.

The work counter excludes recorded idle time. VU1 and flush counters overlap other counters. The EE counter is a residual estimate. None of these measures GPU execution time or individual frame latency. Simulation stayed near its 60 Hz limit across the comparisons.

Run `cargo test -p runtime --lib` for instancing, replay, VIF wrapping and draw size checks. GPU tests require an available adapter. With generated VU1 code present, `cargo test -p game native_gpu_setup` compares the three setup blocks against the interpreter, including all register and memory effects.

## EE follow-up

A separate experiment used the same optimized renderer and exchanged gamecode libraries built with Clang at -O2. An instrumented run counted 67.2 million VU0 FMAC calls and 140.3 million address decoder calls across startup and both views. The instrumented library was excluded from timing.

For a CPU-only check, the local harness linked the actual translated objects and called each selected routine 500,000 times per pass with synthetic inputs. These are medians in milliseconds over eight passes with alternating build order. All three builds produced the same combined checksum.

| EE address | Original | RAM fast path | RAM and vector arithmetic |
| --- | ---: | ---: | ---: |
| 0x001D7658 | 123.5 | 120.0 | 56.5 |
| 0x001C9EE8 | 143.0 | 131.0 | 57.0 |
| 0x00123BA8 | 6.5 | 6.5 | 6.5 |

The village runs below used AA and AF off. Each range spans the two run medians in milliseconds per frame, using the same six summaries per view as above. The EE estimate fell in both views. Active frame work varied considerably, including a slower second view in one optimized run. The two experiments used different gamecode linkage and ran at different times, so compare builds within each experiment only.

| Yaw | Original EE | Optimized EE | Original active work | Optimized active work |
| --- | ---: | ---: | ---: | ---: |
| 0 | 2.85–3.58 | 1.58–2.00 | 14.43–17.91 | 10.61–13.56 |
| 1.57 | 2.38–2.67 | 1.65–2.03 | 11.82–13.00 | 11.55–14.50 |

Run `cargo test -p recomp --test vu0` to compare SIMD and scalar arithmetic, including inactive lanes, exceptional float encodings, accumulator writes and sticky status flags. Rebuild any external gamecode library to pick up the header changes.
