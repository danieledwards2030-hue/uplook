import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const VALIDATOR_DIR = resolve(dirname(fileURLToPath(import.meta.url)), "..");

/** --reference, then DISHYLINK_REFERENCE, then the checkout `npm run reference` makes. */
export function referencePath(flag?: string): string {
  return resolve(flag ?? process.env.DISHYLINK_REFERENCE ?? resolve(VALIDATOR_DIR, ".reference"));
}
