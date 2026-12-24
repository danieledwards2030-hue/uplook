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
packages for GTK 3, WebKitGTK 4.1, xkbcommon, libxdo and Ayatana AppIndicator.

```bash
cargo run --release -p dishy-app
```

That replays bundled samples and touches no network. Add `-- --dish` to poll your
own dish every five seconds, with the original Dishylink closed. It never contacts the
router. The sign-in button needs `cargo build --release` first, which builds the
helper beside the app.

```bash
cargo run --release -p dishy-app -- --self-test .
```

That checks closing to the tray, recording while hidden, the 3D view and the
floating widget on your own system, and saves two screenshots.

## Checking it

There is no ported unit-test suite. Correctness is judged by the validator, which
is written against the original app and never against the Rust code.

Unofficial and not affiliated with SpaceX or Starlink. Based on Dishylink by
DaveyHert, MIT licensed; see [LICENSE](LICENSE).
