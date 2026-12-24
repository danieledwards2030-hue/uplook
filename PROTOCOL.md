# Probe protocol

`uplook-probe` is a long-running process the validator drives over stdio. One JSON
object per line each way, UTF-8, replies in request order.

    → {"id":1,"op":"telemetry.canonicalCause","args":["No pings"]}
    ← {"id":1,"ok":"NO_PINGS"}
    ← {"id":1,"err":{"kind":"error","message":"…"}}
    ← {"id":1,"err":{"kind":"unsupported"}}

`op` is `<module>.<export>`: the file name under the original's `core/` and the
name of its exported function. `args` are that function's positional arguments.
An op the Rust side has not ported answers `unsupported`, which is reported as
"not ported", never as a pass. Error messages are not compared, only that both
sides fail (and `grpcStatus` where the error carries one).

## Values
- Object keys are the original's camelCase names. A key whose value is
  `undefined` is absent; `null` stays `null`.
- `undefined` as a result, or as an argument, is `{"$":"undefined"}`.
- `NaN`, `Infinity`, `-Infinity` are `{"$":"num","v":"NaN"}` and so on.
- Bytes are `{"$":"bytes","v":"<base64>"}`.
- A `Date` is `{"$":"date","ms":<epoch ms>}`.
- A `Map` is `{"$":"map","v":[[key,value],…]}` in insertion order.
- Numbers compare as doubles; a relative difference up to 1e-9 is equal.
- Local-time functions use the process's `TZ`; run both sides under the same one.

## Classes
A sequence on one instance is one request, so the probe holds no state:

    {"op":"telemetry.TelemetryAccumulator","args":[{"new":[21600000],
      "calls":[["seed",[…]],["ingest",[…]]]}]}

The result is the array of each call's return value.

## Ops with no single exported function
| op | args | result |
| :-- | :-- | :-- |
| `grpcWeb.decodeReply` | `{status, headers, body: bytes}` | message bytes, as `grpcWebUnaryCall` returns for that HTTP reply |
| `device.encodeRequest` | proto3 JSON of a `Device.Request` | bytes |
| `device.decodeResponse` | bytes of a `Device.Response` | proto3 JSON |
| `live.<method>` | `"dish"\|"router"`, handle URL, …method args | what `DishClient.<method>` returns, over real HTTP |
| `live.rawField` | `"dish"\|"router"`, handle URL, request field number | must be refused, with nothing sent, for 1009 |

`encodeRequest` bytes are compared after decoding, since field order may differ.
