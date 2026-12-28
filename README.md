<img src="assets/icon.svg" width="96" alt="">

# Uplook

Watches over your Starlink: a Rust and [egui](https://github.com/emilk/egui) rewrite of
[Dishylink](https://github.com/DaveyHert/dishylink), the open-source Starlink
desktop monitor. Early work: the logic is ported, and the app is still a prototype.

| Path | What it is |
| :-- | :-- |
| `crates/uplook-core` | Pure logic: decoding, buckets, rules. No I/O |
| `crates/uplook-device` | Protobuf and gRPC-web client for the dish and router |
| `crates/uplook` | The desktop app |
| `crates/uplook-recorder` | The history kept in the background |
| `crates/uplook-cloud` | The user's own Starlink account |
| `crates/uplook-signin` | The Starlink sign-in window, a separate short-lived process |
| `crates/uplook-probe` | Answers the validator's questions ([PROTOCOL.md](PROTOCOL.md)) |
| `validator/` | Compares this code with the original app, input by input |

## Running it

Needs a current stable [Rust](https://rustup.rs). On Linux, also the development
packages for GTK 3, WebKitGTK 4.1 and xkbcommon.

```bash
cargo run --release -p uplook
```

That shows bundled samples until you sign in to Starlink, then your own dish as your
account sees it: live readings, outages, alignment, your plan and its data use. It works
from anywhere and reads the dish every five seconds while its window is showing. The sign-in button needs `cargo build --release` first, which builds
its helper beside the app.

Add `-- --dish` to read your own dish over your home network every five seconds, with
the original Dishylink closed. It never contacts the router. Where the dish cannot be
reached and you are signed in, the account's readings show instead.

```bash
cargo run --release -p uplook -- --self-test .
```

That checks recording and the 3D view on your own system, and saves a screenshot.

The Network page adds your router and the devices on it, read every fifteen seconds and
only while that page is showing.

### Downloads for Ubuntu and Windows

On GitHub, run **Actions → Ubuntu and Windows**, or tick the boxes when running
**TestFlight (Mac App Store)**. The files are under **Artifacts** on the finished run.
Ticking **Publish** also puts them on the Releases page.
Unzip a newer Windows version into a new folder and open it there: Windows cannot replace
a program that is running, and the recorder moves over by itself.

### History

Once you are signed in, a second copy of the app keeps history in the background, with
no window or icon. The system starts it when you log in to your computer. It reads your
dish through your account every five minutes, which loses nothing because the dish
remembers fifteen, and its obstruction map every hour. It also reads your router's device
list every five minutes, to count what each device uses in a month. The History page shows how it is
doing and turns it off.

Your login is kept encrypted, with its key in the system's keychain. Signing out deletes
it, stops the recorder and keeps the history. Both live in `~/Library/Application
Support/uplook` on macOS and `~/.local/share/uplook` on Linux.

This app was called dishylink-rs until December 2026. Opening it once carries over what
that version kept: its history, login and settings.

What is done and what is next: [ROADMAP.md](ROADMAP.md).

## Fake Starlink (manual viewing)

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

## Checking it

There is no unit-test suite, no test scripts, no test examples, and no test-only hooks
in the app. Correctness is judged by the validator, which is written against the
original app and never against the Rust code.

Unofficial and not affiliated with SpaceX or Starlink. Based on Dishylink by
DaveyHert, MIT licensed; see [LICENSE](LICENSE).
