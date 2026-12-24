// Fetches the original app at the pinned commit into validator/.reference.
// Only core/, public/ and schema/ are checked out: that is all the validator runs.

import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const REPOSITORY = "https://github.com/danieledwards2030-hue/Dishylink.git";
const COMMIT = "3a5df728c840f75c9c5c7da4041e90e814de84a5";

const validator = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const target = join(validator, ".reference");
const git = (...args) =>
  execFileSync("git", ["-C", target, ...args], { encoding: "utf8", stdio: ["ignore", "pipe", "inherit"] }).trim();

if (!existsSync(join(target, ".git"))) {
  mkdirSync(target, { recursive: true });
  git("init", "--quiet");
  git("remote", "add", "origin", REPOSITORY);
  git("sparse-checkout", "set", "core", "public", "schema");
}
git("fetch", "--quiet", "--depth", "1", "--filter=blob:none", "origin", COMMIT);
git("checkout", "--quiet", "--detach", COMMIT);
const head = git("rev-parse", "HEAD");
if (head !== COMMIT) throw new Error(`expected ${COMMIT}, got ${head}`);

// core/ finds @bufbuild/protobuf in the validator's own node_modules, so that has
// to be the version the original locks.
const wanted = JSON.parse(readFileSync(join(target, "package-lock.json"), "utf8")).packages[
  "node_modules/@bufbuild/protobuf"
].version;
const ours = JSON.parse(readFileSync(join(validator, "package.json"), "utf8")).dependencies[
  "@bufbuild/protobuf"
];
if (wanted !== ours)
  throw new Error(`the original locks @bufbuild/protobuf ${wanted}; validator/package.json has ${ours}`);
console.log(`Reference ready at ${target} (${COMMIT.slice(0, 12)})`);
