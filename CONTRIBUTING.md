# Contributing to Uplook

Thanks for helping. For anything bigger than a small fix, open an issue first so we can
agree on it before you spend time on it.

## Making a change

1. Fork the repository and make a branch.
2. Build it as the [README](README.md#building-it) describes.
3. Before you open the pull request, run:

   ```bash
   cargo fmt --check
   ```

   ```bash
   cargo clippy --workspace -- -D warnings
   ```

4. Open a pull request against `main`. Say what changed, why, and how you tried it. Add a
   screenshot if it changes how something looks.

The same checks and the validator run on every pull request, and have to pass before it is
merged. On your first one, they wait for a maintainer to start them.

## Rules that keep people's equipment and accounts safe

[CLAUDE.md](CLAUDE.md) has all of them, and they apply to people too. The main ones:

- **Never send the router `get_ping` (field 1009).** It was followed by router reboots.
- **Never add a new repeating request** to the dish, the router or Starlink without agreeing
  on it in an issue first. Reuse replies already fetched.
- **Never print, log or commit a Starlink login,** and never send it anywhere but Starlink.
- **Never send anyone's location or account details** to another service. No analytics.
- **Try changes that write settings against `tools/fake-starlink.py`,** not real equipment.

## The validator

There is no unit-test suite. The validator compares Uplook's logic with a reference, so
please don't add test scripts or test-only code to the app.

Whoever changes `validator/` must not have read the code in `crates/`, so one pull request
should never change both. [validator/README.md](validator/README.md) explains why.

## Before you share anything

Remove your address, location, device names, serial numbers and account numbers from
screenshots, logs and debug data. Never post a Starlink login or cookie.

By contributing, you agree that your work is under this project's [MIT license](LICENSE).
