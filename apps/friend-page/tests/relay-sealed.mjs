// The relay sees only sealed envelopes (C67, #1468): the closed header, the ciphertext padded to a bucket and the
// signature. Nothing typed, no card or skill name, no task or message ID, no name of a file. Shared by engine-e2e.mjs
// and browser-joined.mjs.

export const HEADER_KEYS = Object.freeze(["alg", "epk", "from", "id", "nonce", "rkid", "to", "ts", "ttl", "v"]);
export const CT_BUCKETS = Object.freeze([256, 1024, 4096, 16384, 65536, 262128]);

/**
 * What is wrong with the envelopes the relay stored, as readable sentences; empty when every envelope is sealed and
 * holds none of the needles.
 * @param {{raw: string}[]} seen
 * @param {string[]} needles
 * @returns {string[]}
 */
export function sealedProblems(seen, needles) {
  /** @type {string[]} */
  const problems = [];
  for (const e of seen) {
    /** @type {any} */
    let env;
    try {
      env = JSON.parse(e.raw);
    } catch {
      problems.push(`not JSON: ${String(e.raw).slice(0, 80)}`);
      continue;
    }
    const keys = env && typeof env === "object" && !Array.isArray(env) ? Object.keys(env).sort() : [];
    if (JSON.stringify(keys) !== JSON.stringify(["ct", "h", "sig"])) {
      problems.push(`outer keys ${JSON.stringify(keys)}: ${String(e.raw).slice(0, 80)}`);
      continue;
    }
    const hkeys = env.h && typeof env.h === "object" && !Array.isArray(env.h) ? Object.keys(env.h).sort() : [];
    if (JSON.stringify(hkeys) !== JSON.stringify(HEADER_KEYS)) problems.push(`header keys ${JSON.stringify(hkeys)}`);
    if (typeof env.ct !== "string") {
      problems.push("ct is not a string");
      continue;
    }
    const ct = Buffer.from(env.ct, "base64url");
    if (!CT_BUCKETS.includes(ct.length - 16)) problems.push(`ciphertext length ${ct.length} is not a bucket`);
    for (const n of needles) {
      if (typeof n === "string" && n.length > 0 && e.raw.includes(n)) problems.push(`the relay saw ${JSON.stringify(n)}`);
    }
  }
  return problems;
}
