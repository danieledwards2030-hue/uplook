# dishylink-rs

A Rust and [egui](https://github.com/emilk/egui) rewrite of
[Dishylink](https://github.com/DaveyHert/dishylink), the open-source Starlink
desktop monitor. Early work: phase 0, a prototype of the risky parts.

| Path | What it is |
| :-- | :-- |
| `crates/dishy-core` | Pure logic: decoding, buckets, rules. No I/O |
| `crates/dishy-device` | Protobuf and gRPC-web client for the dish and router |
| `crates/dishy-app` | The desktop app |
| `crates/dishy-cloud` | The user's own Starlink account, and `starlink-check` |
| `crates/dishy-mcp` | `starlink-mcp`, for AI agents, and `starlink-login` |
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

## What your Starlink account can see

`starlink-check` finds out what can be read about your dish through your account,
from anywhere. It signs you in, asks for each thing once, and prints what came back.
It stores nothing, and prints no login, IDs or addresses. A speed test runs only if
you type yes.

```bash
cargo build --release -p dishy-signin -p dishy-cloud
```

```bash
./target/release/starlink-check
```

On Windows, run `target\release\starlink-check.exe`.

## Letting an AI agent check on your Starlink

`starlink-mcp` is an MCP server that works through your Starlink account, so it can run
on a VPS far from the dish. It reports status, obstructions, alignment, the last 15
minutes and data use, and can run a speed test: one every 30 minutes, four a day. It
cannot reboot, move or reconfigure anything.

**1. On the server** (Ubuntu shown), install Rust and what the build needs, then build
and make the server's key:

```bash
sudo apt install -y build-essential pkg-config libssl-dev
```

```bash
cargo build --release -p dishy-mcp
```

```bash
./target/release/starlink-mcp setup
```

**2. On your own computer**, build the sign-in tool and run it with the `age1...` key the
server printed. It saves `starlink-login.age`, which only that server can open:

```bash
cargo build --release -p dishy-signin -p dishy-mcp
```

```bash
./target/release/starlink-login age1...
```

**3. Copy that file to the server**, then add it there. This also asks Starlink about
your dish, so you see at once whether it works from that machine:

```bash
./target/release/starlink-mcp add-login starlink-login.age
```

**4. Tell your agent** to start `target/release/starlink-mcp`, by its full path and with
no arguments, as a stdio MCP server. In most agents that is:

```json
{ "mcpServers": { "starlink": { "command": "/home/you/dishylink-rs/target/release/starlink-mcp" } } }
```

Repeat steps 2 and 3 when Starlink ends the login. The agent will say so.

The login is kept encrypted in `~/.config/starlink-mcp`, beside the key that opens it.
That protects a copied file, not a server someone has taken over: they could use your
Starlink account. Run it as a user nothing else shares. It must be the same user the
agent runs as, or set `STARLINK_MCP_HOME` for both.

## Checking it

There is no ported unit-test suite. Correctness is judged by the validator, which
is written against the original app and never against the Rust code.

Unofficial and not affiliated with SpaceX or Starlink. Based on Dishylink by
DaveyHert, MIT licensed; see [LICENSE](LICENSE).
