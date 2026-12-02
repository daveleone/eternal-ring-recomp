## What

<!-- What this changes, in a sentence or two. -->

## Testing

<!-- How it was checked: new tests, a run on the game, before/after numbers. -->

- [ ] `cargo test --workspace`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo fmt --all --check`
- [ ] Ran `cargo xtask recomp` and `cargo xtask run` (if it touches the recompiler or runtime)

## Checklist

- [ ] No game files, extracted data or generated code included
- [ ] `docs/progress.md` updated if a milestone moved
- [ ] `include/ps2ctx.h` and `crates/runtime/src/ctx.rs` still match (if `Ctx` changed)
