# CLAUDE.md

Rust/egui rewrite of Dishylink. The original TypeScript app is the reference.

## Hardware safety
- NEVER send the router `get_ping` (field 1009), at any cadence: in the original
  project's trials it was followed by watchdog reboots. `dishy-device` refuses it;
  keep it that way.
- Never add a poll against the dish or router. Reuse replies already fetched.
- Never let two recorders run against the same kit.

## The Starlink account
- The session is a live login: never print, log or commit it, and send it only to
  Starlink. `dishy-cloud` follows no redirects for that reason.
- `dishy-cloud` can send a device only the reads in `Read`, plus one speed test the
  user has asked for. Do not add a general "send any request".
- `starlink-mcp` answers an AI agent: no tool may change anything, bar the speed test
  and its limits, and no answer may carry an ID, address or location.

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
- Differences in one time zone only: first compare the zone data. Node carries its own
  (`process.versions.tz`), Rust uses the system's. To match them, run the validator
  with `TZDIR` pointing at the same release from PyPI's `tzdata`.
- CI-equivalent: `cargo fmt --check`, `cargo clippy --workspace -- -D warnings`, validator.
