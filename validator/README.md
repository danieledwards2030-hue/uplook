# Validator

Feeds the same inputs to the original Dishylink (TypeScript) and to the Rust
rewrite, and reports every difference. There is no other test suite, so this is
what says whether the rewrite is right.

## The rule for anyone changing this directory

**Never look at the Rust code.** Not `crates/`, not its diffs, not its history,
not a branch that contains it, and not to understand a difference either. That
holds for people and for agents, in any checkout. The validator is worth something
only while it is an independent reading of the original: work from the original app,
[PROTOCOL.md](../PROTOCOL.md) and the recorded fixtures. The Rust side is a built
`uplook-probe` that takes inputs and gives answers, and nothing more.

- Someone who has read `crates/` does not change this directory.
- A difference is settled by running the original. If the validator misreads the
  original, fix the validator; otherwise the Rust is wrong.
- The expected answer always comes from calling the original's own code, edited only
  where `src/intended.ts` says so. Never write out what it should be.

## Running it

```sh
npm install
npm run reference      # once: fetches the original at the pinned commit
npm start              # checks ../target/release/uplook-probe
```

| Option | |
| :-- | :-- |
| `--probe "<command>"` | another probe; also `UPLOOK_PROBE`. Paths are relative to `validator/` |
| `--reference <path>` | another checkout of the original; also `DISHYLINK_REFERENCE` |
| `--only telemetry.,live.getStatus` | ops starting with any of these; end with `$` for an exact name |
| `--seed <text>` | repeat a run's random cases. Every run prints its seed |
| `--scale <n>` | more or fewer random cases |
| `--strict` | fail when anything is not ported |

After `--`, as in `npm start -- --only schedule.`. The report goes to
`out/report.json`, with the whole request for each failure it keeps (ten per op
and time zone).

Exit codes: 0 all compared cases match, 1 something differs (or a safety rule was
broken, or nothing was compared), 2 it could not run.

"Not ported" means the probe answered `unsupported`. It is counted apart and is
never a pass.

## Is a green run worth anything?

`npm run selfcheck` answers that, in several minutes. A probe built on the original
itself, with the intended fixes, must match in every case. Leaving out any one fix must
be reported in every case that turns on it. Then faults are put into it on purpose: spoiled
answers (`src/mutations.ts`), every one of which must be reported, and single
changed lines of the original's source, each of which must make some case differ.
Run it after changing the validator.

## What it covers

- `src/cases/`: hand-picked edges, and random cases from a seed.
- `corpus/mined.json`: every call the original's own tests make into `core/`. Those
  tests record how real hardware behaved. Only their inputs are used; what they
  assert is not. Rules lose the fields of an older stored form (`pauseState`), which
  the original's store removes before `core/` sees them. `npm run mine` rebuilds it, and needs a full checkout of the
  original with its packages installed.
- The recorded dish replies in the original's `schema/`.
- Nine time zones for local-time functions, among them ones with no midnight on
  the day the clocks change.
- `src/fakeDevice.ts`: a dish and router on 127.0.0.1 that answer DishClient's
  calls properly and in some thirty broken ways. The requests each side sends are
  compared too, so an extra poll or a retry is a difference.

`src/ops.ts` lists the exports the protocol cannot reach, with the reason for each. A run
fails if the original exports a function that is neither covered nor on that list.
Exported constants are not functions, so they are only checked through what uses them.

**Hardware safety.** Field 1009 (`get_ping`) arriving at the fake device fails the
run, whatever op it came with. Nothing here contacts any address but 127.0.0.1;
the oracle's `fetch` refuses anything else.

## Where PROTOCOL.md left room

The narrowest reading was taken each time:

| Point | Reading |
| :-- | :-- |
| Whole numbers | The 1e-9 tolerance does not apply when both sides are whole numbers below 2^53: they must be equal. On an epoch in milliseconds it would hide an error of nearly two seconds |
| `Set` values | A plain array in insertion order, both as argument (`ClientTotalsCore.observe`'s `liveKeys`) and as result (`notePoll`) |
| `URLSearchParams` | Its query string (`dataMeter.cycleFromParams`) |
| `energySummary` range specs | `{group, fixedSec?}`, without the `startSec` function, which these exports never read |
| Optional arguments | Written as `{"$":"undefined"}` or left off the end; both occur and mean the same |
| `listChanged` | Items are compared by identity in the original, so only lists of text and numbers are asked about |
| Class results | Each call's result as it was when returned, not as later calls changed it |
| Order | Lists and maps are compared in order, object keys are not. Where the original lists an object's keys (`freshDownstreamRouterIds`), the order they arrived in shows |
| Errors | `grpcStatus` is compared as `err.grpcStatus`; one side having it and the other not is a difference. A failure whose text lacks the original's catalog key is only counted |
| `httpStatus` | The original also sets it on replies that are not gRPC. The protocol has no place for it, so it is not compared |
| `core/i18n/locale.ts` | Module name `locale` |
| `encodeRequest` | Both are decoded with the original's schema and compared as JSON, with the size after re-encoding. Choices a reader must accept are ignored: field order, a map entry that leaves out its default key or value, packed numbers. What decoding hides but an encoder should not write is a difference: unknown fields, a value given twice, a default written out in an ordinary field. The requests of `live.*` are compared the same way. `getPing` is never asked for |
| `live.rawField` | Only 1009 is asked. It must fail and send nothing |

## Where the rewrite is meant to differ

The rewrite fixes these bugs of the original, by the owner's decision (see
[DIFFERENCES.md](../DIFFERENCES.md)). Everything else must match exactly.

| Id | The rewrite | Why |
| :-- | :-- | :-- |
| `grpc-message-undecodable` | Keeps a `grpc-message` that is not valid percent-encoding as it was sent. The status counts: 0 succeeds, anything else fails with it | The original throws, which loses the status, or fails a call that had succeeded |
| `message-frame-cut-short` | Fails with gRPC status 2 when a message frame (flag 0) is longer than what is left of the body, unless an earlier frame reported a failure. Other frames are read as far as they go, and fewer than 5 leftover bytes are ignored, as before | The original takes the part that arrived for the whole message |
| `calendar-days-and-weeks` | A daily period runs from the local start of the day to that of the next date, a weekly one to that of the date 7 days on. The start is midnight, or the first moment after it where a clock change skips midnight. Where midnight comes twice it is the first, as in the original | The original adds 24 hours a day. A 25-hour day then ends at 23:00, and usage starts over on every poll of its last hour |
| `ipv6-too-many-groups` | Takes more than eight groups around `::` for what it is, not an address | The original throws a RangeError |
| `schedule-blank-numbers` | A blank weekday, start or end in a timetable parameter is not a number: the weekday is dropped, the window is refused | The original reads it as 0: Sunday, or midnight |
| `history-nan` | `"NaN"` for power, throughput or drop rate in the dish's history reads as 0, like a missing reading | The original keeps the text and joins it into the sums |
| `adopted-entry-moves` | When `ClientTotalsCore` adopts an entry for a device back under a new id, the entry moves from the key it was filed under, and no other entry is touched. That key becomes an alias of the new one straight after the entry's own old id does, and aliases that led to it are led on | The original clears the entry's own key. A merged device's entry is filed under another, stays there too, and the device is listed twice; and whatever else is filed under its own key is lost |

Month keys and calendar starts keep the original's behaviour on days without a
midnight, because saved history is filed under them.

`src/intended.ts` holds each rule as the smallest edit to the original's source,
applied to a copy as it is loaded. The original runs beside it unedited, so the
report can count, for each id, the cases where the fix changes the answer. In those
the original's own answer is a failure, named as such: a fix cannot be missing
unnoticed. A full run also fails if no case reaches one of them.

## Left out on purpose

- Throughput, drop rate or power of `"Infinity"`, which the original keeps as text.
- A weekly period on a fraction of a weekday, which `cycleFromParams` lets through.
- Ring counters above 2^53, lone surrogates in text, and numbers written as hex.
