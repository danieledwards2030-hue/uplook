# CLAUDE.md

Uplook: a Rust/egui rewrite of Dishylink. The original TypeScript app is the reference.
Called dishylink-rs before; that name stays only where old data is carried over.

## Hardware safety
- NEVER send the router `get_ping` (field 1009), at any cadence: in the original
  project's trials it was followed by watchdog reboots. `uplook-device` refuses it;
  keep it that way.
- Never add a poll against the dish or router. Reuse replies already fetched. These are
  approved, all through the account. While the window is showing: the dish's history
  every five seconds and its status every minute. Only while the Network page is showing:
  the router's client list every fifteen seconds, its status and radio temperatures every
  minute and its log every five minutes. In the background: the dish's history and the
  router's client list every five minutes, the dish's obstruction map every hour, and its
  status hourly to learn which router is its own (every five minutes until it has one).
  Only while a user-started speed test is running: one `getSpeedtestStatus` check before
  starting (to follow a test already in progress and record any previous test id), then
  `getSpeedtestStatus` every 1.5 seconds for up to 90 seconds.
  Only around a pause/unpause or rename made by the user or by a rule the user created:
  one `wifiGetConfig` immediately before the write (to keep every other device's settings
  unchanged), and one `wifiGetConfig` read-back immediately after to confirm.
  Only when the user opens or changes Dish settings (never by the background recorder,
  no polling): one `dishGetConfig` when the Dish settings page opens, one per click of the
  Refresh button on that page, one `dishGetConfig` after a dish settings change, and the
  single narrow `dishSetConfig` write for that click.
  Only when the user opens or changes Router settings (never by the background recorder,
  no polling): one `wifiGetConfig` when the Router settings page opens, one immediately
  before a router settings change, one after it, and the single narrow write for that click
  (never retried automatically). WiFi network changes wait about 45 seconds without contacting
  the router before the single check afterward.
  Only when the user clicks and confirms a maintenance action (never by the background
  recorder, never retried automatically, no new polling): `reboot` (dish or main router,
  router under `router-write.lock`) or `dishClearObstructionMap`.
  Only while the Satellites view is open (never in demo mode, never in the background
  recorder): one GET to `https://celestrak.org/NORAD/elements/gp.php?GROUP=starlink&FORMAT=csv`,
  cached on disk and refreshed at most once every 6 hours. Stop immediately on any non-200
  response (no retry loops) and use the saved copy. Never send the user's location, login,
  or account details to CelesTrak. Approximate dish location reuses `H3CellId` from
  telemetry and `serviceAddress.geoLocation` from the service line, with no new Starlink
  requests and no map tile requests.
  Only while Setup Helper's Aim step is visible (never in demo mode, never in the
  background recorder): the dish's status every 5 seconds for at most 15 minutes before
  asking the user to continue, replacing the normal status read while active. Only when
  Setup Helper's Sky step opens or the user clicks Refresh on that step: one
  `dishGetObstructionMap` read.
- Never let two recorders run against the same kit.

## The Starlink account
- The session is a live login: never print, log or commit it, and send it only to
  Starlink. `uplook-cloud` follows no redirects for that reason.
- On disk it lives only in `uplook-cloud`'s `Vault`, encrypted. Every process refreshes it
  through there, one at a time, because Starlink may replace it on any refresh.
- `uplook-cloud` can send a device only the reads in `Read`, plus one speed test the
  user has asked for, `dish_config` (`dishGetConfig`), `router_config` (`wifiGetConfig`),
  and the narrow `set_device_paused`, `rename_device`, `rename_mesh_node`,
  `set_custom_dns`, `set_wifi_networks`, `set_bypass_mode`, `set_snow_melt_mode`,
  `set_sleep_schedule_changes`, `set_update_window`, `set_update_deferral`,
  `reboot_dish`, `reboot_router`, and `clear_obstruction_map` requests.
  Do not add a general "send any request".

## Checking work
- No test scripts, test examples or test-only hooks in the app. The validator is the only automated check of behaviour.
- No unit-test suite, by decision. `validator/` compares the Rust code with the
  original app through `uplook-probe`; see PROTOCOL.md.
- Whoever writes or changes `validator/` must never read the Rust code: no opening
  `crates/`, its diffs or its history. They work from the original app and
  PROTOCOL.md, and meet the Rust only as a built `uplook-probe` they send inputs to.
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
