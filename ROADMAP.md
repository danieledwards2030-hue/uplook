# Roadmap

Everything the app is meant to do, and where each part stands. "Logic ported" means the
rules exist in `uplook-core` and pass the validator, but no screen uses them yet.

## Monitoring

| Feature | State |
| :-- | :-- |
| Live readings through the account, every five seconds while the window shows | Done |
| Tiles for speed, latency, power, ping success and obstruction, with sparklines and detail panels | Done |
| Throughput, latency and power over 15 minutes, 1 hour and 6 hours; latency by its worst; outages as red bands | Done |
| Background recorder, on macOS and Linux | Done; Windows to do |
| Data and latency by day, week and month, from recorded history | Done |
| Energy in kWh by day, week and month, with honest gaps | Done |
| Folding minutes older than a year into months, to save space | Logic ported |
| Bringing in history from the original Dishylink | To do |
| Obstruction map as a sky dome | Done; read once per dish, colours to refine |
| Obstruction time-lapse from hourly snapshots, a week back | Done |
| Sky view with satellites passing overhead, and pass details | To do |
| Alignment dials | Done |
| Events and outages, with what each one means | Done, a year back |
| Dish panel: firmware, GPS, subsystems, links | Done |
| Dish alerts, graded by severity | Done |
| Alert bell and system notifications | Done on macOS and Linux, each told once by the app or the recorder: outages of ten seconds or more, a dish that stops answering (never cleared just by going quiet past an hour; only a real reply clears it), dish alerts. With the window closed, dish alerts are checked hourly; router alerts only while Network is open. Windows to do |
| Speed test on demand | Done (pre-start check, id/sample staleness guard, 3 poll retries) |
| Light, dark and system themes | To do; Material 3 dark only |

## Account

| Feature | State |
| :-- | :-- |
| Plan, billing cycles, daily data use, allowance and overage | Done |
| Amounts charged and invoices | No known source, in the original either |
| Remembering the sign-in, encrypted | Done; expired login preserves last real readings (or `—`) without falling back to sample data |

## Network

| Feature | State |
| :-- | :-- |
| Devices, their speeds, vendor, type and last seen | In progress (status fallback works in app; confirm on real hardware) |
| Speeds by device over hours, not only while the page is open | To do |
| Naming devices, and joining two records of one device | Done (narrow router rename with 64-char limit, pre-read + missing/empty/shortened list guard persisted to `0600` disk cache + read-back check of other entries even on no-effect, reversible per-dish join/undo; try on real hardware) |
| Data use by device this month | In progress (recorder reads main client list only; confirm on real hardware when devices are connected) |
| Router status, alerts, temperatures, mesh nodes and event log | Done |
| Pausing a device, never the one the app runs on | Done (narrow pause/unpause with pre-read + always warns on missing/empty list + `0600` per-router saved-list guard across restarts + post-write other-entry check even on no-effect + read-back without retry on lost reply/HTTP 502-504/unreadable reply, refuses pausing when this Mac is unknown or matches target/joined entries with fresh address check right before send, confirmation modal for internet access, one-click Unpause; try on real hardware) |
| Network rules: allowance, schedule or countdown, for a device or a group | Done (shared `uplook-cloud` router write + OS file lock with 30s timeout, shared `uplook-recorder` host detection reading `device-prefs.json`, pre-send crash-safe ownership, 3-failure pause stop with endless 5m/1h release retries, missing-list-safe release/reconcile, protobuf-omitted `blocked` handling for Starlink-app unpause override with "Unpaused by you — next applies" status, offline Unpause, Keep paused handover, 15s schedule/countdown ticks without extra data polls, wake-from-sleep catch-up, quiet-dish skip, groups with shared/per-device allowance, member states, usage, Turn off/on, Restart and offline-member-safe editing, "No change scheduled" / "Next: allowed again" / "Next: pauses" wording, pre-action release prompts; try on real hardware) |

## Settings

All of these write to the dish or router, so each gets its own narrow request and a
confirmation where it interrupts service.

| Feature | State |
| :-- | :-- |
| Snow melt, sleep schedule, update window and three-day deferral | Done (Part 5A: narrow `dishGetConfig` on open, Refresh click and post-write + single-field `dishSetConfig` writes with apply flags, read-back proof, ambiguous-reply handling matching `router_write.rs` including gRPC 4/14, unreadable replies and login expiry after sending, omitted-default handling including midnight UTC, start + wake time inputs with `"6 h"` length display and clock-change note, midpoint update window labels without raw values, neutral `"Asleep until ..."` across top bar, Home and Dish settings with offline-alert suppression, quiet `OUTAGE_SLEEPING` recorded as `"Scheduled sleep"`, single shared wake-overdue notice keyed to wake time across app and recorder, in-flight write persistence across page changes; try on real hardware) |
| Reboot the dish and reset its obstruction map (stow/unstow stays in the Starlink app) | Done (Part 5B approved: narrow single-shot requests with confirmations, Stow/Unstow removed because a stowed dish loses its account link — motorized dishes note to use the Starlink app; `"Starlink doesn't allow this through your account."` only on permission/unsupported refusals, `"Couldn't do this right now."` otherwise, pre-send expiry says `"Nothing was sent"`, dish-named result banners stay across dish switches, `saw_silence`/lower-uptime 10-minute reboot grace via `pending-reboots.json` with neutral `"Restarting"` on Home; unproven through Starlink account) |
| Router reboot | Done (Part 5B approved: `Router settings` page linked from Settings and Network, `reboot` sent under `router-write.lock` with confirmation and dish-switch banner persistence) |
| Router details, mesh node rename, and custom DNS | Done (Part 5C: read-only firmware with `"Open Network to load this"` hint before Network is opened, country, and mesh nodes with trust state; mesh node rename with missing/empty/shortened list guard, Close-only when whole list or target node is missing, single-list missing-node warning, and post-write comparison of every other node ignoring `incarnation` using `build_mesh_configs` / `mesh_name_refusal`; custom DNS up to 4 addresses with `normalize_nameservers`, draft preservation across mesh renames, and "Automatic (Starlink)" disabled when already Automatic plus warning modal; card-local saving/waiting/result banners inside each card across Router and Dish settings; holds `router-write.lock` from pre-read to check afterward; bypass/offline/asleep gating; unproven on real hardware) |
| WiFi networks: rename, password, subnet, add, remove | Logic ported (Part 5D; waits until after first Mac App Store release) |
| Bypass mode | Logic ported (Part 5E; waits until after first Mac App Store release) |
| Router address | Left out (Uplook reaches the router through the account) |
| Copy debug data | Done (Part 5B approved: strict explicit allowlist JSON of in-memory status, config, and alerts — omits `wifi.config`, IPv4/IPv6 prefixes, ports, DHCP/HTTP domains, TLS certs, and embedded IDs; preview modal before copying, zero network requests) |

## Mac App Store (Apple silicon, macOS 13+)

| Stage | State |
| :-- | :-- |
| A: App Group storage, Data Protection Keychain login (Apple encryption only), direct `WKWebView` sign-in (no `wry`/`tao`), `getifaddrs` host detection ignoring `02:00:00:00:00:00` | Done (verify on real Mac) |
| B: Embedded `UplookRecorder.app` via `SMAppService.agent` (off until turned on) and recorder-only `UNUserNotificationCenter` notifications with real status & System Settings link | Done (verify on real Mac) |
| C: `"Prepare to move"` in cargo version and user-chosen verified import into App Group (`NSOpenPanel`, refuses if old recorder running, skips lock files & login, gates recording/rules until Import or Start fresh) | Done (verify on real Mac) |
| D: Completely offline demo mode covering every screen, Privacy Policy link & draft (`docs/privacy-policy.md`), truthful encryption & non-affiliation notes, CLI/env test hooks stripped from store build | Done |
| E: `macos/app-store/` bundle templates/entitlements/privacy manifest and `testflight.yml` building real `uplook` + `uplook-recorder` (`uplook-probe` & `uplook-signin` excluded; `trials/mas-trials/` kept until first real build works on Mac) | Done (awaiting validation & approval to upload) |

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
