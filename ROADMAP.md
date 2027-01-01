# Roadmap

Everything the app is meant to do, and where each part stands. "Logic ported" means the
rules exist in `uplook-core` and pass the validator, but no screen uses them yet.

## Monitoring

| Feature | State |
| :-- | :-- |
| Live readings through the account, every five seconds while the window shows | Done |
| Tiles for speed, latency, power, ping success and obstruction, with sparklines and detail panels | Done |
| Throughput, latency and power over 15 minutes, 1 hour and 6 hours; latency by its worst; outages as red bands | Done |
| Background recorder, on macOS, Linux, and Windows | Done (LaunchAgent on macOS, XDG autostart entry on Linux, `Run` registry entry on Windows) |
| Data and latency by day, week and month, from recorded history | Done |
| Energy in kWh by day, week and month, with honest gaps | Done |
| Folding minutes older than a year into months, to save space | Done (`month` table compacted during recording; shown under Activity → Monthly, this year) |
| Exporting history (CSV and JSON) | Done (Settings → Export history: daily summary + archived months, outages, speed tests, or full JSON; Copy or Save with RFC-4180 formula-safe CSV; never exports login, IPs, MACs, or location) |
| Redacted monthly health report | Done (Activity and Settings → Export history: `Last 30 days` or any recorded month; uptime, outage breakdown excluding scheduled sleep, latency, speed tests, data, energy/cost, and firmware changes; strict redaction omitting IDs, IPs, MACs, location, WiFi names, and device names; preview modal with Copy & Save) |
| Energy cost & off-grid battery estimator | Done (per-dish electricity rate, currency, and battery Wh in `energy-prefs.json`; cost estimates on Activity energy totals/tooltips/months and estimated runtime on the Dish page) |
| Firmware change timeline & before/after impact | Done (dish and router versions logged in `firmware` table from existing status reads; vertical markers on Activity charts and 7-day before/after comparison on the Dish page) |
| Keyboard shortcuts & quick device filter | Done (`Cmd/Ctrl+1–5`, `Cmd/Ctrl+[`, `Cmd/Ctrl+]`, `Cmd/Ctrl+K`, `/` on Network list, collapsible shortcut reference in Settings → About; search bar filtering devices by name, vendor, IP, MAC, link, and status) |
| Bringing in history from the original Dishylink | To do |
| Obstruction map as a sky dome | Done; read once per dish, colours to refine |
| Obstruction time-lapse from hourly snapshots, a week back | Done |
| Sky view with satellites passing overhead, and pass details | Done (full Satellites view opened from Home's sky view: CelesTrak OMM/GP CSV cached 6h only while view is open, stops on non-200, never sends location or runs in recorder, supports 6-digit NORAD IDs, background SGP4 propagation paused when hidden, smooth Overhead dome to 3D Globe, map zoom to 40x with bundled public-domain land, lakes, borders and place names (`tools/build-map.py`), satellites drawn as Starlink satellites facing their direction of travel, clickable details, dashed line from the dish to the likely connected satellite marked as an estimate, bundled demo sample) |
| Alignment dials | Done |
| Before and after a move | Done (on the Dish page: notes the dish's angle from status replies already read, 3° or more counts as a move, or the user can say which day; compares up to 7 recorded days each side, with finished speed tests now saved) |
| Data forecast | Done (Home and Plan: pace of the last 7 full days; one notification a cycle if a plan's allowance will not last) |
| When dropouts happen | Done (Activity: last 30 recorded days by local hour, obstructions apart from the rest; a pattern is claimed only when it is clear) |
| Dishes side by side | Done (dish menu, "Compare dishes": from the account's own list and the recorded history, so no new requests) |
| Events and outages, with what each one means | Done, a year back |
| Dish panel: firmware, GPS, subsystems, links | Done (with approximate Location card hidden until clicked: manual entry → `H3CellId` → registered address, labeled approximate, Open in Apple Maps, zero map tiles) |
| Dish alerts, graded by severity | Done |
| Alert bell and system notifications | Done on macOS, Linux, and Windows (native WinRT toasts on Windows), each told once by the app or the recorder: outages of ten seconds or more, a dish that stops answering (never cleared just by going quiet past an hour; only a real reply clears it), dish alerts, plus local quiet hours in `alerts-prefs.json` with optional critical alert override (still logs in bell and Activity). With the window closed, dish alerts are checked hourly; router alerts only while Network is open. |
| Speed test on demand | Done (pre-start check, id/sample staleness guard, 3 poll retries) |
| Light, dark and system themes | Done (Material 3 Dark, Light, and System in Settings → Appearance, saved in `theme.json`; 3D sky dome and satellite globe keep dark space backdrops) |

## Account

| Feature | State |
| :-- | :-- |
| Plan, billing cycles, daily data use, allowance and overage | Done |
| Amounts charged and invoices | No known source, in the original either |
| Remembering the sign-in, encrypted | Done; expired login preserves last real readings (or `—`) without falling back to sample data |
| Local backup & restore | Done (Settings → Backup & restore: strict allowlist of settings JSON files plus optional `history.db` snapshot via `VACUUM INTO`; validates JSON and SQLite integrity with trusted schemas disabled before atomic install; refuses while recording is active; never copies or restores the Starlink login, lock files, or satellite cache) |

## Network

| Feature | State |
| :-- | :-- |
| Devices, their speeds, vendor, type and last seen | In progress (status fallback works in app; disambiguates duplicate device names; confirm on real hardware) |
| Speeds by device over hours, not only while the page is open | Done (`client_speed` table retained 24h from the existing 5-minute client read with zero new requests; 6h/24h chart on each device page) |
| Per-device daily usage chart (7d/30d) & rule log | Done (`client_daily` 35-day deltas and `rule_log` 30-day action history on each device page, from existing 5-minute reads and rule events with zero new requests) |
| Naming devices, and joining two records of one device | Done (narrow router rename with 64-char limit, pre-read + missing/empty/shortened list guard persisted to `0600` disk cache + read-back check of other entries even on no-effect, reversible per-dish join/undo; try on real hardware) |
| Data use by device this month | In progress (recorder reads main client list only; confirm on real hardware when devices are connected) |
| Router status, alerts, temperatures, mesh nodes and event log | Done |
| Pausing a device, never the one the app runs on | Done (narrow pause/unpause with pre-read + one-time per-router prompt when `clientConfigs` is empty and nothing is expected, skips harmless saved entries with no custom name/schedule, no duplicate banner+popup, duplicate-name host warning, `0600` per-router saved-list guard across restarts, post-write other-entry check, read-back without retry, refuses pausing this Mac with fresh address check; try on real hardware) |
| Device alerts: new devices, and chosen devices joining or leaving | Done (from the recorder's existing five-minute client list, off by default, silent first list, `gone` only after three complete reads; says when recording or notifications are off; try on real hardware) |
| Network rules: allowance, schedule or countdown, for a device or a group | Done (shared `uplook-cloud` router write + OS file lock with 30s timeout, shared `uplook-recorder` host detection reading `device-prefs.json`, pre-send crash-safe ownership, empty-`clientConfigs` question shown directly on Rules page instead of burning attempts, 3-failure pause stop with endless 5m/1h release retries, missing-list-safe release/reconcile, protobuf-omitted `blocked` handling for Starlink-app unpause override, offline Unpause, Keep paused handover, 15s schedule/countdown ticks without extra data polls, wake-from-sleep catch-up, quiet-dish skip, groups with shared/per-device allowance, member states, usage, Turn off/on, Restart and offline-member-safe editing, rule snooze `Allow 1h` / `Until 7 AM` / `Resume now` with immediate release for exclusively held devices, quick rule presets, pre-action release prompts; try on real hardware) |

## Settings

All of these write to the dish or router, so each gets its own narrow request and a
confirmation where it interrupts service.

| Feature | State |
| :-- | :-- |
| Setup helper: dish, aim, sky, router, speed test, alerts, summary | Done (progress kept per dish in `setup-helper.json` and changed only under its lock; Aim reads the status with the history every five seconds, one at a time, and hides guidance that failed or is over 15 seconds old; changes no dish or router setting; try on real hardware) |
| Snow melt, sleep schedule, update window and three-day deferral | Done (Part 5A: narrow `dishGetConfig` on open, Refresh click and post-write + single-field `dishSetConfig` writes with apply flags, read-back proof, ambiguous-reply handling matching `router_write.rs` including gRPC 4/14, unreadable replies and login expiry after sending, omitted-default handling including midnight UTC, start + wake time inputs with `"6 h"` length display and clock-change note, midpoint update window labels without raw values, neutral `"Asleep until ..."` across top bar, Home and Dish settings with offline-alert suppression, quiet `OUTAGE_SLEEPING` recorded as `"Scheduled sleep"`, single shared wake-overdue notice keyed to wake time across app and recorder, in-flight write persistence across page changes; try on real hardware) |
| Reboot the dish and reset its obstruction map (stow/unstow stays in the Starlink app) | Done (Part 5B approved: narrow single-shot requests with confirmations, Stow/Unstow removed because a stowed dish loses its account link — motorized dishes note to use the Starlink app; `"Starlink doesn't allow this through your account."` only on permission/unsupported refusals, `"Couldn't do this right now."` otherwise, pre-send expiry says `"Nothing was sent"`, dish-named result banners stay across dish switches, `saw_silence`/lower-uptime 10-minute reboot grace via `pending-reboots.json` with neutral `"Restarting"` on Home; unproven through Starlink account) |
| Router reboot | Done (Part 5B approved: `Router settings` page linked from Settings and Network, `reboot` sent under `router-write.lock` with confirmation and dish-switch banner persistence) |
| Router details, mesh node rename, and custom DNS | Done (Part 5C: read-only firmware with `"Open Network to load this"` hint before Network is opened, country, and mesh nodes with trust state; mesh node rename with missing/empty/shortened list guard, Close-only when whole list or target node is missing, single-list missing-node warning, and post-write comparison of every other node ignoring `incarnation` using `build_mesh_configs` / `mesh_name_refusal`; custom DNS up to 4 addresses with `normalize_nameservers`, draft preservation across mesh renames, and "Automatic (Starlink)" disabled when already Automatic plus warning modal; card-local saving/waiting/result banners inside each card across Router and Dish settings; holds `router-write.lock` from pre-read to check afterward; bypass/offline/asleep gating; unproven on real hardware) |
| WiFi networks: rename, password, subnet, add, remove | Done (Part 5D: `uplook_core::router_networks` validation, zeroized passwords never saved or logged, pre-read changed-list refusal, 45-second drop wait before single read-back, post-subnet host recheck guard; try on real hardware) |
| Bypass mode | Done (Part 5E: narrow `set_bypass_mode` under `router-write.lock`, `BYPASS` typed confirmation and rule-pause release offer when turning on, recovery-only `"Turn off bypass mode"` when state is unknown; try on real hardware) |
| Router address | Left out (Uplook reaches the router through the account) |
| Copy debug data | Done (Part 5B approved: strict explicit allowlist JSON of in-memory status, config, and alerts — omits `wifi.config`, IPv4/IPv6 prefixes, ports, DHCP/HTTP domains, TLS certs, and embedded IDs; preview modal before copying, zero network requests) |
| Audit fixes 1–8 | Done: a pause that could not be confirmed stays owned by its rule and is released; an expired login waits 30 minutes and is kept until replaced or signed out; an unreadable `rules.json` stops rules and is never overwritten; one settings read per release and none while a question is unanswered; minutes older than 90 days are added up by the hour; files and system status are cached while drawing; SQLite updated (checked against a stand-in on Linux, not on a Mac or real equipment) |
| Security and concurrency hardening | Done: updated D-Bus crates, disabled SQLite trusted schemas during reads and imports, rejected symlinks and added size caps and `0700` staging on folder import, blocked CelesTrak redirects with a 32 MiB cap and private cache file, validated `SHORT_VERSION` in `testflight.yml`, cleared spent cycle state on rule edits and woke for unheld rule-paused devices, handed over devices on direct Sign out and Keep paused, cancelled pending writes and matched router outcomes by dish ID on dish switch, reset Rules forms on dish switch, serialized sign-in and sign-out, stopped Linux/Windows recorders on sign-out, restricted macOS, Linux, and Windows sign-in navigation (and blocked popups) plus cookie settling, switched to thread-safe `getpwuid_r`, and locked `device-prefs.json`, `dish-configs.json` and `pending-reboots.json` while keeping host choices synced with `rules.json` |
| Audit fixes (0.2.1) | Done: fixed Windows `GetAdaptersAddresses` `unsafe` bounds and macOS `sockaddr_dl` length check; claimed `AUTH_GEN` synchronously and cancelled open `uplook-signin` processes on sign-out; committed `TelemetryAccumulator` cursor and outage notices only after SQLite write succeeds; recomputed group `acted_this_cycle` on edits; tagged Windows `stop-flag` with replacement exe path and dropped locks before deleting; moved backup restore store suspension off the UI thread with timeout abort, retry, post-restore reloads, and `Disconnected` handling; isolated Demo mode from real recorder/autostart files and fixed Demo summary cards and dropout alignment; expired stale `pending-reboots.json` entries; checked target `client_id` in `empty_means_only_uplook_unpaused` and recorded confirmed `in_doubt` pauses; cleared `still_paused` when re-held; cleared `overview.error` on dish switch and scoped cross-dish UI spinners/modals; fixed Sign-out modal Cancel/Escape; added reliable Windows WebView2 temp-dir cleanup and memory zeroization for sessions, gRPC frames, and cookie headers (plus `kSecAttrComment` metadata for `mac_dp_vault::age()`); fixed Setup Helper `uptimeS` parsing, Starlink Mini `mapReferenceFrame` fallback, idle `feed::demo()` loop, minimized Satellites CSV re-parse, feature-matrix `compile_error!` guards, `checked_mul`/aspect clamps, and cached macOS `notify-status.json` reads |

## Mac App Store (Apple silicon, macOS 15+)

| Stage | State |
| :-- | :-- |
| A: App Group storage, Data Protection Keychain login (Apple encryption only), direct `WKWebView` sign-in (no `wry`/`tao`), `getifaddrs` host detection ignoring `02:00:00:00:00:00` | Done (verify on real Mac) |
| B: Embedded `UplookRecorder.app` via `SMAppService.agent` (off until turned on) and recorder-only `UNUserNotificationCenter` notifications with real status & System Settings link | Done (verify on real Mac) |
| C: `"Prepare to move"` in cargo version and user-chosen verified import into App Group (`NSOpenPanel`, refuses if old recorder running, skips lock files & login, gates recording/rules until Import or Start fresh) | Done (verify on real Mac) |
| D: Completely offline demo mode covering every screen, Privacy Policy link & draft (`docs/privacy-policy.md`), truthful encryption & non-affiliation notes, CLI/env test hooks stripped from store build | Done |
| E: `macos/app-store/` bundle templates/entitlements/privacy manifest and `testflight.yml` building real `uplook` + `uplook-recorder` (`uplook-probe` & `uplook-signin` excluded; `trials/mas-trials/` removed after the first TestFlight build worked on Mac) | Done (awaiting validation & approval to upload) |

## Order

1. Pausing and network rules
2. Speed test, alert bell
3. Settings and maintenance
4. Mac App Store release (Apple silicon)
5. WiFi networks (5D) and bypass mode (5E)
6. Satellites, themes
7. Installers and updates for unsandboxed macOS and Windows

## Left out on purpose

- Content filtering: a bad write can take the WiFi down until a physical reset
- The browser extensions, the floating widget and the menu bar icon
