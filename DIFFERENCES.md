# Intended differences

Decision: the rewrite fixes the original's bugs, except where people's saved history
depends on the behaviour. Everything not listed here must match the original.
Expected results follow from the rule as written, never from what the Rust does.

| # | Where | The original | The rewrite |
| :-- | :-- | :-- | :-- |
| 1 | gRPC trailers | A `grpc-message` with a malformed `%` escape throws, losing the status, even when the status is 0 | A message that cannot be percent-decoded is kept as sent. The status always counts: 0 succeeds, anything else fails with it |
| 2 | gRPC-web message frames | A message frame (flag 0) whose length runs past the end of the body is accepted as a short message | The reply fails with gRPC status 2, unless an earlier frame already reported a failure. Any other cut-short frame is read as far as it goes, and fewer than 5 leftover bytes are ignored, both as before |
| 3 | `periodBounds`, daily and weekly | Days are a fixed 24 hours, so a period ends at the wrong hour across a clock change and usage resets on every poll | A day runs from its local start to the next day's local start; a week from its weekday's local start to that weekday's local start 7 dates later. Monthly, custom and billing are unchanged |
| 4 | `expandIpv6` and callers | More than eight groups around `::` throws | Not an address: `null`, as for any other malformed one |
| 5 | `parseScheduleParam` | A blank weekday reads as Sunday, and an empty start or end as minute 0 | Neither is a number, so the entry is treated as any other unreadable one is |
| 6 | Dish readings of `"NaN"` in power, throughput or drop rate | Joined as text into the sums | Reads as 0, like a missing reading |
| 7 | `ClientTotalsCore.observe`, adopting an entry | An entry can be filed under a merged device's key, not its own. When its device returns with a new id, the entry stays there as well, so the device is listed twice, and any other entry filed under the device's old id is deleted | The entry moves: it is listed once, under the new key, and no other entry is touched. The key it was filed under becomes an alias of the new key, just as its old id does and straight after it, and aliases that led to it now lead to the new key |

"Local start" of a day is midnight, or the first moment after it on a day whose
midnight a clock change skips.

## Kept on purpose

`monthKeyOf`, `latencyMonthKeyOf` and the calendar starts built like them give 01:00
on some first-of-month days in zones that skip midnight. Saved history is keyed that
way, so the rewrite does the same.
