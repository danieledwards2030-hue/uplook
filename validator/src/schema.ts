// The device schema, for making messages and for reading back what was encoded.
// Encoding inputs is all it does; what a reply means is always the original's call.

import {
  createFileRegistry,
  fromBinary,
  fromJson,
  toBinary,
  toJson,
  type DescField,
  type DescMessage,
  type JsonValue,
  type Registry,
} from "@bufbuild/protobuf";
import { FeatureSet_FieldPresence, FileDescriptorSetSchema } from "@bufbuild/protobuf/wkt";
import type { Wire } from "./codec.ts";
import { FORBIDDEN_FIELD } from "./ops.ts";
import type { Rng } from "./rng.ts";

const SCALAR = {
  1: "double", 2: "float", 3: "int64", 4: "uint64", 5: "int32", 8: "bool", 9: "string", 12: "bytes", 13: "uint32",
} as Record<number, string>;

export class Schema {
  private readonly registry: Registry;
  readonly request: DescMessage;
  readonly response: DescMessage;

  constructor(protoset: Uint8Array) {
    const registry = createFileRegistry(fromBinary(FileDescriptorSetSchema, protoset));
    this.registry = registry;
    this.request = registry.getMessage("SpaceX.API.Device.Request")!;
    this.response = registry.getMessage("SpaceX.API.Device.Response")!;
  }

  encode(type: DescMessage, json: unknown): Uint8Array {
    return toBinary(type, fromJson(type, json as JsonValue, { registry: this.registry }));
  }

  /** What an encoded request says, for comparing two that may have used the
   *  freedom protobuf leaves an encoder. `size` is that of the original library's
   *  own encoding of it; `odd` lists what the JSON leaves out. */
  describeRequest(body: Uint8Array): Wire {
    const message = fromBinary(this.request, body);
    const json = toJson(this.request, message, { registry: this.registry });
    return { json: json as Wire, size: toBinary(this.request, message).length, odd: oddities(this.request, body) };
  }

  /** The same request, encoded in another way protobuf allows. */
  reworded(body: Uint8Array): Uint8Array {
    return reworded(this.request, body);
  }

  /** Random proto3 JSON for a message, touching every kind of field it has. */
  randomJson(type: DescMessage, rng: Rng, depth = 0): Record<string, unknown> {
    const out: Record<string, unknown> = {};
    const likely = depth === 0 ? 0.5 : Math.min(0.9, 6 / Math.max(6, type.fields.length)) * (depth > 4 ? 0.4 : 1);
    const usable = (field: DescField) => !(type === this.request && field.number === FORBIDDEN_FIELD);
    for (const field of type.fields)
      if (!field.oneof && usable(field) && rng.chance(likely)) out[field.jsonName] = this.fieldJson(field, rng, depth);
    for (const oneof of type.oneofs) {
      if (depth > 0 && rng.chance(0.2)) continue;
      const field = rng.pick(oneof.fields.filter(usable));
      out[field.jsonName] = this.fieldJson(field, rng, depth);
    }
    return out;
  }

  /** As above, with the request or response field chosen for it. */
  randomFor(type: DescMessage, fieldName: string, rng: Rng): Record<string, unknown> {
    const field = type.fields.find((candidate) => candidate.jsonName === fieldName)!;
    return { [fieldName]: this.fieldJson(field, rng, 0) };
  }

  private fieldJson(field: DescField, rng: Rng, depth: number): unknown {
    switch (field.fieldKind) {
      case "scalar":
        return scalarJson(field.scalar, rng);
      case "enum":
        return enumJson(field.enum.values, rng);
      case "message":
        return this.messageJson(field.message, rng, depth + 1);
      case "list":
        return rng.list(0, depth > 3 ? 1 : 4, () =>
          field.listKind === "message"
            ? this.messageJson(field.message, rng, depth + 1)
            : field.listKind === "enum"
              ? enumJson(field.enum.values, rng)
              : scalarJson(field.scalar, rng),
        );
      case "map":
        return Object.fromEntries(
          rng.list(0, 3, () => [
            String(scalarJson(field.mapKey, rng)),
            field.mapKind === "message"
              ? this.messageJson(field.message, rng, depth + 1)
              : field.mapKind === "enum"
                ? enumJson(field.enum.values, rng)
                : scalarJson(field.scalar, rng),
          ]),
        );
    }
  }

  private messageJson(type: DescMessage, rng: Rng, depth: number): unknown {
    if (type.typeName === "google.protobuf.Timestamp")
      return rng.pick(["2026-07-10T10:40:00Z", "2026-07-10T10:40:00.120Z", "1970-01-01T00:00:00Z", "2026-07-10T10:40:00.000000001Z"]);
    return this.randomJson(type, rng, depth);
  }
}

function enumJson(values: readonly { name: string; number: number }[], rng: Rng): string | number {
  // A number the schema does not know is what newer firmware sends.
  return rng.chance(0.06) ? 9_999 : rng.pick(values).name;
}

function scalarJson(type: number, rng: Rng): unknown {
  switch (SCALAR[type]) {
    case "double":
      return rng.pick([0, 1.5, -2.25, 1e300, "NaN", "Infinity", "-Infinity", rng.float(-1e6, 1e6), 0.1]);
    case "float":
      return rng.chance(0.15) ? rng.pick([0, "NaN", "Infinity", "-Infinity", 0.1, 1e-40, 3.4e38, 16_777_216]) : rng.f32(-1e3, 1e6);
    case "int64":
      return rng.pick(["0", "-1", "9223372036854775807", "-9223372036854775808", String(rng.int(-1e15, 1e15))]);
    case "uint64":
      return rng.pick(["0", "1", "18446744073709551615", "9007199254740993", String(rng.int(0, 9e15))]);
    case "int32":
      return rng.pick([0, -1, 2_147_483_647, -2_147_483_648, rng.int(-1000, 1000)]);
    case "uint32":
      return rng.pick([0, 1, 4_294_967_295, rng.int(0, 5000)]);
    case "bool":
      return rng.chance(0.7);
    case "string":
      return rng.pick(["", "a", "ut01-02", "Café ☕ 😀", 'quote " \\ back', "line\nbreak\u0001", "192.168.1.1"]);
    case "bytes":
      return Buffer.from(rng.list(0, 6, () => rng.int(0, 255))).toString("base64");
    default:
      throw new Error(`no random value for protobuf scalar ${type}`);
  }
}

interface WireField {
  number: number;
  wireType: number;
  /** The value: without the length in front, where it has one. */
  value: Uint8Array;
}

function varintAt(body: Uint8Array, start: number): { value: number; end: number } {
  let value = 0;
  for (let at = start, scale = 1; at < body.length && at < start + 10; at++, scale *= 128) {
    value += (body[at] & 0x7f) * scale;
    if (body[at] < 0x80) return { value, end: at + 1 };
  }
  throw new Error("ends inside a number");
}

function fieldsOf(body: Uint8Array): WireField[] {
  const fields: WireField[] = [];
  for (let at = 0; at < body.length; ) {
    const tag = varintAt(body, at);
    const [number, wireType] = [Math.floor(tag.value / 8), tag.value % 8];
    let [from, to] = [tag.end, tag.end];
    if (wireType === 0) to = varintAt(body, from).end;
    else if (wireType === 1) to += 8;
    else if (wireType === 5) to += 4;
    else if (wireType === 2) {
      const length = varintAt(body, from);
      [from, to] = [length.end, length.end + length.value];
    } else throw new Error(`wire type ${wireType}`);
    if (to > body.length) throw new Error("ends inside a field");
    fields.push({ number, wireType, value: body.subarray(from, to) });
    at = to;
  }
  return fields;
}

function varintBytes(value: number): number[] {
  const out: number[] = [];
  for (; value > 0x7f; value = Math.floor(value / 128)) out.push((value % 128) | 0x80);
  return [...out, value];
}

const written = ({ number, wireType, value }: WireField): Uint8Array =>
  Buffer.concat([Uint8Array.from([...varintBytes(number * 8 + wireType), ...(wireType === 2 ? varintBytes(value.length) : [])]), value]);

/** Zero in any scalar type, or empty. Minus zero is neither. */
const isDefault = ({ wireType, value }: WireField): boolean => value.every((byte) => (wireType === 0 ? byte & 0x7f : byte) === 0) && (wireType !== 2 || value.length === 0);

/**
 * What an encoder should not have written, though decoding hides it: fields the
 * schema lacks, one value given twice, and defaults written out where only
 * leaving them out is allowed.
 *
 * Not listed, because a reader must accept either: the order of fields, whether a
 * map entry spells out a default key or value, and whether numbers are packed.
 */
function oddities(type: DescMessage, body: Uint8Array, path = "", out: string[] = []): string[] {
  const seen = new Set<string>();
  const once = (name: string, where: string) => {
    if (seen.has(name)) out.push(`${where}: given twice`);
    seen.add(name);
  };
  for (const wire of fieldsOf(body)) {
    const field = type.fields.find((candidate) => candidate.number === wire.number);
    if (!field) {
      out.push(`${path}#${wire.number}: not in the schema`);
      continue;
    }
    const where = `${path}${field.jsonName}`;
    if (field.fieldKind === "map") {
      const parts = fieldsOf(wire.value);
      for (const part of parts) if (part.number > 2) out.push(`${where} entry #${part.number}: not in the schema`);
      for (const number of [1, 2]) if (parts.filter((part) => part.number === number).length > 1) out.push(`${where} entry #${number}: given twice`);
      const key = parts.find((part) => part.number === 1);
      once(`${field.number} ${key && !isDefault(key) ? Buffer.from(key.value).toString("hex") : ""}`, `${where} key`);
      if (field.mapKind === "message") for (const part of parts) if (part.number === 2) oddities(field.message, part.value, `${where}{}.`, out);
    } else if (field.fieldKind === "list") {
      if (field.listKind === "message") oddities(field.message, wire.value, `${where}[].`, out);
      else if (wire.wireType === 2 && wire.value.length === 0 && field.packed) out.push(`${where}: empty list written out`);
    } else {
      once(field.oneof ? `oneof ${field.oneof.name}` : String(field.number), where);
      if (field.fieldKind === "message") oddities(field.message, wire.value, `${where}.`, out);
      else if (field.presence === FeatureSet_FieldPresence.IMPLICIT && isDefault(wire)) out.push(`${where}: default written out`);
    }
  }
  // Fields may come in any order, and so may these.
  return path === "" ? out.sort() : out;
}

function reworded(type: DescMessage, body: Uint8Array): Uint8Array {
  const fields = fieldsOf(body).map((wire): WireField => {
    const field = type.fields.find((candidate) => candidate.number === wire.number);
    if (field?.fieldKind === "map") {
      const parts = fieldsOf(wire.value)
        .map((part) => (part.number === 2 && field.mapKind === "message" ? { ...part, value: reworded(field.message, part.value) } : part))
        .filter((part) => !isDefault(part));
      return { ...wire, value: Buffer.concat(parts.reverse().map(written)) };
    }
    const message = field?.fieldKind === "message" || (field?.fieldKind === "list" && field.listKind === "message") ? field.message : null;
    return message ? { ...wire, value: reworded(message, wire.value) } : wire;
  });
  // Last field first; repeated ones keep their order among themselves.
  return new Uint8Array(Buffer.concat(fields.sort((a, b) => b.number - a.number).map(written)));
}

/** Fields of every wire type that no version of the schema has, as a newer
 *  device's reply might carry. */
export function unknownFields(): Uint8Array {
  const tag = (field: number, wireType: number) => varintBytes(field * 8 + wireType);
  return Uint8Array.from([
    ...tag(19_001, 2), 3, 1, 2, 3,
    ...tag(19_002, 0), ...varintBytes(300),
    ...tag(19_003, 5), 1, 2, 3, 4,
    ...tag(19_004, 1), 1, 2, 3, 4, 5, 6, 7, 8,
  ]);
}

/** The top-level field numbers in an encoded message, or null if it is not one. */
export function topLevelFields(body: Uint8Array): number[] | null {
  const fields: number[] = [];
  let at = 0;
  const varint = (): number => {
    let value = 0;
    for (let shift = 1; ; shift *= 128) {
      if (at >= body.length || shift > 2 ** 63) throw new Error("ends early");
      const byte = body[at++];
      value += (byte & 0x7f) * shift;
      if (byte < 0x80) return value;
    }
  };
  try {
    while (at < body.length) {
      const tag = varint();
      fields.push(Math.floor(tag / 8));
      const wireType = tag % 8;
      if (wireType === 0) varint();
      else if (wireType === 1) at += 8;
      else if (wireType === 2) {
        // Read first: `at += varint()` would use the `at` from before the read.
        const length = varint();
        at += length;
      }
      else if (wireType === 5) at += 4;
      else return null;
    }
    return at === body.length ? fields : null;
  } catch {
    return null;
  }
}
