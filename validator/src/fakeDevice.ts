// A stand-in dish and router: a local gRPC-web server that answers the calls
// DishClient makes, well or badly, and keeps every request it was sent.
//
// On real routers a get_ping (field 1009) was followed by reboots, so one
// arriving here fails the whole run, whichever op it came with.

import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import type { AddressInfo, Socket } from "node:net";
import { FORBIDDEN_FIELD } from "./ops.ts";
import { topLevelFields } from "./schema.ts";

export interface SeenRequest {
  path: string;
  method: string;
  contentType: string;
  grpcWeb: string;
  /** The request message, out of its frame; null when it was not one whole frame. */
  message: Uint8Array | null;
  fields: number[] | null;
}

/** The proper answer to a request; `variant` 0 is the realistic one. */
export type Replies = (field: number, target: string, variant: number) => Uint8Array | null;

const frame = (flag: number, payload: Uint8Array): Buffer => {
  const head = Buffer.alloc(5);
  head[0] = flag;
  head.writeUInt32BE(payload.length, 1);
  return Buffer.concat([head, payload]);
};
const trailers = (text: string): Buffer => frame(0x80, Buffer.from(text));
const OK = trailers("grpc-status: 0\r\n\r\n");

interface Reply {
  status?: number;
  headers?: Record<string, string>;
  /** Written one after the other, `gapMs` apart. */
  chunks?: Uint8Array[];
  delayMs?: number;
  gapMs?: number;
  /** Cut the connection once this much has been sent. */
  hangUp?: boolean;
}

const page = "<!doctype html><html><head><title>Router login</title></head><body>Sign in</body></html>";
const web = { "content-type": "application/grpc-web+proto" };

/** How the device behaves, by name; `message` is its proper answer. */
export const SCENARIOS: Record<string, (message: Uint8Array) => Reply> = {
  normal: (message) => ({ chunks: [frame(0, message), OK] }),
  "status-in-headers": (message) => ({ headers: { "grpc-status": "0" }, chunks: [frame(0, message)] }),
  "no-status": (message) => ({ chunks: [frame(0, message)] }),
  "one-chunk": (message) => ({ chunks: [Buffer.concat([frame(0, message), OK])] }),
  "split-everywhere": (message) => {
    const whole = Buffer.concat([frame(0, message), OK]);
    const size = Math.max(1, Math.ceil(whole.length / 7));
    return { chunks: Array.from({ length: Math.ceil(whole.length / size) }, (_, i) => whole.subarray(i * size, (i + 1) * size)), gapMs: 2 };
  },
  slow: (message) => ({ delayMs: 350, chunks: [frame(0, message), OK] }),
  "slow-body": (message) => ({ chunks: [frame(0, message), OK], gapMs: 200 }),
  "empty-message": () => ({ chunks: [frame(0, new Uint8Array()), OK] }),
  "two-messages": (message) => ({ chunks: [frame(0, new Uint8Array()), frame(0, message), OK] }),
  "unknown-frame": (message) => ({ chunks: [frame(0x01, Buffer.from("skipped")), frame(0, message), OK] }),
  "trailers-first": (message) => ({ chunks: [OK, frame(0, message)] }),
  "error-in-headers": () => ({ headers: { "grpc-status": "12", "grpc-message": "unimplemented" } }),
  "error-in-headers-permission": () => ({ headers: { "grpc-status": "7", "grpc-message": "permission denied" } }),
  "error-in-trailers": () => ({ chunks: [trailers("grpc-status: 5\r\ngrpc-message: not%20found\r\n")] }),
  "error-after-message": (message) => ({ chunks: [frame(0, message), trailers("grpc-status: 13\r\ngrpc-message: internal\r\n")] }),
  "error-shouted": () => ({ chunks: [trailers("Grpc-Status:14\r\nGRPC-MESSAGE:unavailable")] }),
  "error-undecodable": () => ({ chunks: [trailers("grpc-message: 100% broken\r\ngrpc-status: 13\r\n")] }),
  "ok-undecodable": (message) => ({ chunks: [frame(0, message), trailers("grpc-status: 0\r\ngrpc-message: 100% fine\r\n")] }),
  "error-with-http-500": () => ({ status: 500, headers: { "grpc-status": "8" } }),
  "http-400": () => ({ status: 400, chunks: [Buffer.from("bad request")] }),
  "http-401": () => ({ status: 401 }),
  "http-403": () => ({ status: 403 }),
  "http-404-html": () => ({ status: 404, headers: { "content-type": "text/html" }, chunks: [Buffer.from(page)] }),
  "http-502": () => ({ status: 502 }),
  "http-503-body": () => ({ status: 503, chunks: [Buffer.from("upstream")] }),
  "html-200": () => ({ headers: { "content-type": "text/html" }, chunks: [Buffer.from(page)] }),
  "empty-body": () => ({ chunks: [] }),
  "empty-body-with-status": () => ({ headers: { "grpc-status": "0" }, chunks: [] }),
  "only-ok-trailers": () => ({ chunks: [OK] }),
  "truncated-header": () => ({ chunks: [Buffer.from([0, 0, 0])] }),
  "truncated-message": (message) => ({ chunks: [frame(0, message).subarray(0, 5 + Math.floor(message.length / 2))] }),
  "truncated-trailers": (message) => ({ chunks: [frame(0, message), OK.subarray(0, 12)] }),
  "truncated-by-one": (message) => ({ chunks: [message.length > 0 ? frame(0, message).subarray(0, 4 + message.length) : Buffer.from([0, 0, 0, 0, 1])] }),
  "truncated-after-error": (message) => ({ chunks: [trailers("grpc-status: 9\r\n"), Buffer.from([0, 0, 0, 0, 200]), message.subarray(0, 100)] }),
  "frame-too-long": () => ({ chunks: [Buffer.from([0, 0xff, 0xff, 0xff, 0xff, 1, 2, 3])] }),
  "not-protobuf": () => ({ chunks: [frame(0, Buffer.from([0xff, 0xff, 0xff, 0xff, 0xff])), OK] }),
  "other-reply": () => ({ chunks: [frame(0, Uint8Array.from([0x1a, 0x02, 0x34, 0x32])), OK] }), // apiVersion alone
  "hang-up-at-once": () => ({ hangUp: true, chunks: [] }),
  "hang-up-midway": (message) => ({ hangUp: true, headers: { "content-length": String(message.length + 500) }, chunks: [frame(0, message).subarray(0, 5 + Math.floor(message.length / 2))] }),
};

/** Scenarios an intended fix may change; only there is the original asked too. */
export const FIXED_SCENARIOS = new Set([
  "error-undecodable", "ok-undecodable", "truncated-message", "truncated-by-one", "truncated-after-error", "truncated-trailers", "truncated-header", "frame-too-long",
]);

/** Scenarios that take real time, kept to a few calls. */
export const SLOW_SCENARIOS = new Set(["slow", "slow-body"]);

export class FakeDevice {
  readonly seen: SeenRequest[] = [];
  readonly violations: string[] = [];
  private readonly server: Server;
  private readonly sockets = new Set<Socket>();

  constructor(private readonly replies: Replies) {
    this.server = createServer((request, response) => {
      this.serve(request, response).catch(() => response.destroy());
    });
    this.server.on("connection", (socket) => {
      this.sockets.add(socket);
      socket.on("close", () => this.sockets.delete(socket));
    });
  }

  async start(): Promise<void> {
    await new Promise<void>((resolve) => this.server.listen(0, "127.0.0.1", resolve));
  }

  stop(): void {
    this.server.close();
    for (const socket of this.sockets) socket.destroy();
  }

  /** Where one side finds a target behaving as named. `caller` keeps the two
   *  sides' requests apart. */
  url(caller: string, scenario: string, target: string): string {
    const { port } = this.server.address() as AddressInfo;
    return `http://127.0.0.1:${port}/${caller}/${scenario}/${target}/SpaceX.API.Device.Device/Handle`;
  }

  /** What arrived since the last call. */
  takeSeen(): SeenRequest[] {
    return this.seen.splice(0);
  }

  private async serve(request: IncomingMessage, response: ServerResponse): Promise<void> {
    const parts: Buffer[] = [];
    for await (const part of request) parts.push(part as Buffer);
    const body = Buffer.concat(parts);
    const whole = body.length >= 5 && body[0] === 0 && body.readUInt32BE(1) === body.length - 5;
    const message = whole ? new Uint8Array(body.subarray(5)) : null;
    const fields = message && topLevelFields(message);
    const path = request.url ?? "/";
    this.seen.push({
      path,
      method: request.method ?? "",
      contentType: request.headers["content-type"] ?? "",
      grpcWeb: String(request.headers["x-grpc-web"] ?? ""),
      message,
      fields,
    });
    // Also looked for in a body too mangled to be a frame.
    const loose = fields ?? topLevelFields(new Uint8Array(body));
    if (loose?.includes(FORBIDDEN_FIELD))
      this.violations.push(`get_ping (field ${FORBIDDEN_FIELD}) was sent to ${path}`);

    // "/<caller>/<scenario>~<variant>/<target>/…"
    const [, , behaviour = "", target = ""] = path.split("/");
    const [scenario, variant = "0"] = behaviour.split("~");
    const make = SCENARIOS[scenario];
    const field = fields?.find((number) => number >= 1000);
    const answer = field === undefined ? null : this.replies(field, target, Number(variant));
    if (!make || !answer) {
      response.writeHead(200, { ...web, "grpc-status": "12", "grpc-message": "unimplemented" }).end();
      return;
    }
    const reply = make(answer);
    if (reply.delayMs) await new Promise((resolve) => setTimeout(resolve, reply.delayMs));
    const chunks = reply.chunks ?? [];
    if (reply.hangUp && chunks.length === 0) return void request.socket.destroy();
    response.writeHead(reply.status ?? 200, { ...web, ...reply.headers });
    for (const [index, chunk] of chunks.entries()) {
      if (index > 0 && reply.gapMs) await new Promise((resolve) => setTimeout(resolve, reply.gapMs));
      await new Promise<void>((resolve) => response.write(chunk, () => resolve()));
    }
    if (reply.hangUp) request.socket.destroy();
    else response.end();
  }
}
