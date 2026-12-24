# dishylink-rs

A Rust and [egui](https://github.com/emilk/egui) rewrite of
[Dishylink](https://github.com/DaveyHert/dishylink), the open-source Starlink
desktop monitor. Early work: the logic is ported, and the app is still a prototype.

| Path | What it is |
| :-- | :-- |
| `crates/dishy-core` | Pure logic: decoding, buckets, rules. No I/O |
| `crates/dishy-device` | Protobuf and gRPC-web client for the dish and router |
| `crates/dishy-app` | The desktop app |
| `crates/dishy-cloud` | The user's own Starlink account |
| `crates/dishy-signin` | The Starlink sign-in window, a separate short-lived process |
| `crates/dishy-probe` | Answers the validator's questions ([PROTOCOL.md](PROTOCOL.md)) |
| `validator/` | Compares this code with the original app, input by input |

## Running it

Needs a current stable [Rust](https://rustup.rs). On Linux, also the development
packages for GTK 3, WebKitGTK 4.1 and xkbcommon.

```bash
cargo run --release -p dishy-app
```

That shows bundled samples until you sign in to Starlink, then your own dish as your
account sees it: live readings, outages, alignment, your plan and its data use. It works
from anywhere, reads the dish every five seconds while its window is showing, and
forgets the login when it closes. The sign-in button needs `cargo build --release` first, which builds
its helper beside the app.

Add `-- --dish` to read your own dish over your home network every five seconds, with
the original Dishylink closed. It never contacts the router. Where the dish cannot be
reached and you are signed in, the account's readings show instead.

```bash
cargo run --release -p dishy-app -- --self-test .
```

That checks recording and the 3D view on your own system, and saves a screenshot.

What is done and what is next: [ROADMAP.md](ROADMAP.md).

## Checking it

There is no ported unit-test suite. Correctness is judged by the validator, which
is written against the original app and never against the Rust code.

Unofficial and not affiliated with SpaceX or Starlink. Based on Dishylink by
DaveyHert, MIT licensed; see [LICENSE](LICENSE).
