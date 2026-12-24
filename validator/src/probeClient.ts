// Talks PROTOCOL.md to one probe process, and survives it misbehaving.

import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { createInterface } from "node:readline";
import type { Outcome, Wire } from "./codec.ts";

const REPLY_TIMEOUT_MS = 20_000;
const MOST_RESTARTS = 25;

export type Answer = Outcome | { unsupported: true } | { broken: string };

interface Waiting {
  id: number;
  settle: (answer: Answer) => void;
  timer: NodeJS.Timeout;
}

export class ProbeClient {
  private child: ChildProcessWithoutNullStreams | null = null;
  private waiting: Waiting[] = [];
  private nextId = 1;
  private stderr = "";
  restarts = -1;

  constructor(
    private readonly command: string[],
    private readonly env: NodeJS.ProcessEnv,
  ) {}

  ask(op: string, args: Wire[]): Promise<Answer> {
    const child = this.child ?? this.start();
    if (!child) return Promise.resolve({ broken: `the probe kept stopping: ${this.lastWords()}` });
    const id = this.nextId++;
    return new Promise((settle) => {
      const timer = setTimeout(
        () => this.lose(child, `no reply within ${REPLY_TIMEOUT_MS / 1000} s`),
        REPLY_TIMEOUT_MS,
      );
      this.waiting.push({ id, settle, timer });
      child.stdin.write(`${JSON.stringify({ id, op, args })}\n`);
    });
  }

  stop(): void {
    this.child?.stdin.end();
    this.child?.kill();
    this.child = null;
  }

  private lastWords(): string {
    return this.stderr.trim().split("\n").slice(-3).join(" | ").slice(0, 400) || "nothing on stderr";
  }

  private start(): ChildProcessWithoutNullStreams | null {
    if (this.restarts >= MOST_RESTARTS) return null;
    this.restarts += 1;
    const child = spawn(this.command[0], this.command.slice(1), { env: this.env, stdio: "pipe" });
    this.child = child;
    child.stderr.setEncoding("utf8").on("data", (text: string) => {
      this.stderr = (this.stderr + text).slice(-4_000);
    });
    child.stdin.on("error", () => undefined); // reported by the exit below
    child.on("error", (error) => this.lose(child, `could not run: ${error.message}`));
    // "close" comes after the last of its output, so replies it did send count.
    child.on("close", (code, signal) => this.lose(child, `the probe stopped (${signal ?? code})`));
    createInterface({ input: child.stdout }).on("line", (line) => this.receive(child, line));
    return child;
  }

  /** The request at the front was being worked on, so it is the one to blame;
   *  the rest are asked again of a fresh process. */
  private lose(child: ChildProcessWithoutNullStreams, reason: string): void {
    if (this.child !== child) return;
    this.child = null;
    child.kill("SIGKILL");
    const lost = this.waiting.splice(0);
    for (const [index, { settle, timer }] of lost.entries()) {
      clearTimeout(timer);
      settle({ broken: index === 0 ? `${reason}: ${this.lastWords()}` : "lost" });
    }
  }

  private receive(child: ChildProcessWithoutNullStreams, line: string): void {
    if (this.child !== child || line.trim() === "") return;
    const first = this.waiting[0];
    if (!first) return this.lose(child, `an uninvited reply: ${line.slice(0, 200)}`);
    let reply: { id?: unknown; ok?: Wire; err?: { kind?: unknown } };
    try {
      reply = JSON.parse(line) as typeof reply;
    } catch {
      return this.lose(child, `a reply that is not JSON: ${line.slice(0, 200)}`);
    }
    if (reply?.id !== first.id)
      return this.lose(child, `reply ${JSON.stringify(reply?.id)} where ${first.id} was due`);
    this.waiting.shift();
    clearTimeout(first.timer);
    const hasOk = Object.hasOwn(reply, "ok");
    if (hasOk === Object.hasOwn(reply, "err"))
      return first.settle({ broken: `needs exactly one of ok and err: ${line.slice(0, 200)}` });
    if (hasOk) return first.settle({ ok: reply.ok! });
    if (reply.err?.kind === "unsupported") return first.settle({ unsupported: true });
    if (reply.err?.kind !== "error")
      return first.settle({ broken: `unknown error kind: ${line.slice(0, 200)}` });
    first.settle({ err: reply.err as { kind: string } });
  }
}
