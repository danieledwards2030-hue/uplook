# CLAUDE.md

Rust/egui rewrite of Dishylink. The original TypeScript app is the reference.

## Hardware safety
- NEVER send the router `get_ping` (field 1009), at any cadence: in the original
  project's trials it was followed by watchdog reboots. `dishy-device` refuses it;
  keep it that way.
- Never add a poll against the dish or router. Reuse replies already fetched.
- Never let two recorders run against the same kit.

## Checking work
- No unit-test suite, by decision. `validator/` compares the Rust code with the
  original app through `dishy-probe`; see PROTOCOL.md.
- Whoever writes or changes `validator/` must never read the Rust code: no opening
  `crates/`, its diffs or its history. They work from the original app and
  PROTOCOL.md, and meet the Rust only as a built `dishy-probe` they send inputs to.
- So validator work goes to a separate agent, never to one that has seen `crates/`.
- When the two disagree, fix the Rust. If the validator seems to misread the
  original, report the input and the original's behaviour to the validator's agent,
  without showing it any Rust.
- The original's bugs are fixed, not copied, except where saved history depends on
  them. Each one is described in DIFFERENCES.md, as behaviour, before it is changed.
- CI-equivalent: `cargo fmt --check`, `cargo clippy --workspace -- -D warnings`, validator.
