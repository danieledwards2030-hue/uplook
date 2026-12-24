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
- The validator is written from the original app only. Do not change it to make
  the Rust code pass: fix the Rust, or show that the validator misreads the original.
- CI-equivalent: `cargo fmt --check`, `cargo clippy --workspace -- -D warnings`, validator.
