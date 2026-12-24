# Roadmap

Everything the app is meant to do, and where each part stands. "Logic ported" means the
rules exist in `dishy-core` and pass the validator, but no screen uses them yet.

## Monitoring

| Feature | State |
| :-- | :-- |
| Live readings through the account, every five seconds while the window shows | Done |
| Tiles for speed, latency, power, ping success and obstruction, with sparklines and detail panels | Done |
| Throughput, latency and power over 15 minutes, 1 hour and 6 hours; latency by its worst; outages as red bands | Done, from what this run of the app has seen |
| The same by day, week and month, from recorded history | Needs the recorder |
| Energy in kWh by day, week and month, with honest gaps | Logic ported; needs the recorder |
| Obstruction map as a sky dome | Done; read once per dish, colours to refine |
| Obstruction time-lapse from hourly snapshots | Needs the recorder |
| Sky view with satellites passing overhead, and pass details | To do |
| Alignment dials | Done |
| Events and outages, with what each one means | Done, from the dish's own log |
| Dish panel: firmware, GPS, subsystems, links | Done |
| Dish alerts, graded by severity | Done |
| Alert bell, router alerts and system notifications | To do |
| Speed test on demand | Request ready; needs a screen |
| Light, dark and system themes | To do; dark only |

## Account

| Feature | State |
| :-- | :-- |
| Plan, billing cycles, daily data use, allowance and overage | Done |
| Amounts charged and invoices | No known source, in the original either |
| Remembering the sign-in, encrypted | To do |

## Network

| Feature | State |
| :-- | :-- |
| Devices, their speeds, vendor, type, names and last seen | Logic ported; needs router reads |
| Data use by device and by day, week and month | Logic ported; needs the recorder |
| Router temperatures, mesh nodes and event log | To do |
| Pausing a device, never the one the app runs on | Logic ported; needs an account write |
| Network rules: allowance, schedule or countdown, for a device or a group | Logic ported; needs the recorder and pausing |

## Settings

All of these write to the dish or router, so each gets its own narrow request and a
confirmation where it interrupts service.

| Feature | State |
| :-- | :-- |
| Snow melt, sleep schedule, update window and three-day deferral | To do |
| Reboot the dish, reset its obstruction map, stow and unstow | To do |
| Mesh trust, router firmware and country, router reboot | To do |
| WiFi networks: rename, password, subnet, add, remove | Logic ported |
| Custom DNS and bypass mode | Logic ported |
| Router address | To do |
| Copy debug data | To do |

## Order

1. The recorder, which history, energy, usage and rules all wait on
2. Speed test, alert bell, remembered sign-in
3. Router and devices
4. Pausing and network rules
5. Settings and maintenance
6. Satellites, time-lapse, themes
7. Installers and updates for macOS and Windows

## Left out on purpose

- Content filtering: a bad write can take the WiFi down until a physical reset
- The browser extensions, the floating widget and the menu bar icon
