<img src="assets/icon.svg" width="96" alt="">

# Uplook

A desktop app that watches over your Starlink, written in Rust with
[egui](https://github.com/emilk/egui). It runs on macOS, Windows and Linux.

Unofficial. Not affiliated with, or approved by, SpaceX or Starlink.

![The Home page: live speed, latency, power and obstructions, with charts and a 3D view of the sky](docs/screenshots/home.png)

## What it does

- Live download, upload, latency, power use and obstructions
- A 3D view of your sky, and a globe of Starlink satellites
- History of outages, data and power use, kept in the background
- When dropouts tend to happen, and how they changed after you moved your dish
- Two or more dishes side by side
- The devices on your Starlink router, with rules that pause them on a schedule, at a data
  limit or after a set time
- Alerts, speed tests, a setup helper, and settings for your dish and router
- A demo mode with sample data, which needs no account

## Screenshots

All with sample data.

<table>
<tr>
<td width="50%"><img src="docs/screenshots/satellites-globe.png" alt="A globe with Starlink satellites and the dish"><br>Starlink satellites around the globe</td>
<td width="50%"><img src="docs/screenshots/satellites-overhead.png" alt="Satellites above the dish, one marked as likely connected"><br>Satellites over your dish, with an estimate of the one in use</td>
</tr>
<tr>
<td width="50%"><img src="docs/screenshots/before-after-move.png" alt="A table comparing dropouts and latency before and after a move"><br>Before and after moving your dish</td>
<td width="50%"><img src="docs/screenshots/dropouts-by-hour.png" alt="A chart of dropouts by hour of the day"><br>What time of day dropouts happen</td>
</tr>
<tr>
<td width="50%"><img src="docs/screenshots/compare-dishes.png" alt="Live and daily figures for two dishes"><br>Two dishes side by side</td>
<td width="50%"><img src="docs/screenshots/devices.png" alt="A list of connected devices with pause buttons"><br>Devices on your router, with rules to pause them</td>
</tr>
</table>

## Your data

You sign in on Starlink's own page. Your login is encrypted on your computer and sent only
to Starlink. History, rules and settings stay on your computer. There are no analytics,
ads or tracking. The satellite view downloads public positions from CelesTrak and sends it
neither your location nor your account details.

| System | Where it is kept |
| :-- | :-- |
| macOS | `~/Library/Application Support/uplook` |
| macOS, from TestFlight | The app's own group container |
| Windows | `%LOCALAPPDATA%\uplook` |
| Linux | `~/.local/share/uplook` |

## Installing it

**Ubuntu 24.04 or newer, Intel or AMD:** download the `.deb` from the Releases page, then:

```bash
sudo apt install ./uplook_0.2.0_amd64.deb
```

**Windows:** download the `.zip` from the Releases page, unzip the whole folder and open
`uplook.exe`. The app is not signed, so Windows may warn you: choose **More info**, then
**Run anyway**. To update, unzip the new version into a new folder and open it there:
Windows cannot replace a program that is running, and the recorder moves over by itself.

**macOS 15 or newer, Apple silicon:** through TestFlight.

Record in the background on only one computer. Two would each try to run your rules.

## How it reads your Starlink

Everything goes through your Starlink account, so it works away from home. The dish is
read every five seconds while the window shows, and the router every fifteen while the
Network page does.

A second copy of the app, with no window or icon, records in the background. The system
starts it when you log in. It reads your dish and your router's device list every five
minutes, and the obstruction map every hour. Settings shows how it is doing and turns it
off. Signing out deletes the login and keeps the history.

## Building it

Needs [Rust](https://rustup.rs). On Linux, also the development packages for GTK 3,
WebKitGTK 4.1 and xkbcommon.

```bash
cargo build --release
```

```bash
cargo run --release -p uplook
```

Build everything first, as above: the sign-in window is a helper beside the app.

To read your own dish over your home network instead of through your account:

```bash
cargo run --release -p uplook -- --dish
```

To check recording and the 3D view on your own system and save a screenshot:

```bash
cargo run --release -p uplook -- --self-test .
```

| Path | What it is |
| :-- | :-- |
| `crates/uplook-core` | Pure logic: decoding, buckets, rules. No I/O |
| `crates/uplook-device` | Protobuf and gRPC-web client for the dish and router |
| `crates/uplook` | The desktop app |
| `crates/uplook-recorder` | The history kept in the background |
| `crates/uplook-cloud` | The user's own Starlink account |
| `crates/uplook-signin` | The Starlink sign-in window, a separate short-lived process |
| `crates/uplook-probe` | Answers the validator's questions ([PROTOCOL.md](PROTOCOL.md)) |
| `validator/` | Checks the logic against a reference, input by input |

### Making the downloads

On GitHub, run **Actions → Ubuntu and Windows**, or tick the boxes when running
**TestFlight (Mac App Store)**. The files are under **Artifacts** on the finished run.
Ticking **Publish** also puts them on the Releases page.

### Fake Starlink (manual viewing)

`tools/fake-starlink.py` is a small Python 3 stdlib server bound strictly to `127.0.0.1`
that speaks synthetic Starlink account JSON and gRPC-web responses (and refuses field
`1009` / `get_ping`). It never touches real hardware or logins. Use it to open the app
by hand with sample data.

```bash
python3 tools/fake-starlink.py --port 18427 --scenario normal
cargo run --release -p uplook -- --fake-starlink 18427
```

Supported scenarios include `normal`, `speedtest-already-running`,
`speedtest-stale-result`, `speedtest-no-id`, `speedtest-flaky-status`,
`router-alerts`, `dish-offline`, `no-internet`, `outage`, and
`clients-in-status-only`.

### Checking it

There is no unit-test suite, no test scripts, no test examples, and no test-only hooks in
the app. Correctness is judged by the validator, which is never written from the Rust code.

What is done and what is next: [ROADMAP.md](ROADMAP.md).

## Contributing

Bug reports and pull requests are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md).
Report security problems privately: see [SECURITY.md](SECURITY.md).

## License

MIT. See [LICENSE](LICENSE), whose copyright notice has to stay with every copy.
