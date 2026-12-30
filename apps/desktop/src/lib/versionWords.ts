// A0b (#68): Dee's words for a runtime version Batonly does not support yet.
// The same on macOS, Windows and Linux; the terminal words are in
// `crates/batonly-connector/src/version_words.rs`.

/** What is wrong with a runtime version, as `share_detect` and `sharing_turn_on` name it. */
export type VersionProblem =
  | "openclaw_too_new"
  | "openclaw_too_old"
  | "openclaw_unreadable"
  | "hermes_unsupported"
  | "hermes_unreadable";

/** The OpenClaw version that works today. If several are reviewed, write them with "or". */
export const OPENCLAW_SUPPORTED = "2026.11.3";

/** The Hermes commit that works today, and the short form the words name. */
export const HERMES_SUPPORTED_COMMIT = "b5f15a6d3188e94f815d504d5ebbeb926e1bd08a";
export const HERMES_SUPPORTED = HERMES_SUPPORTED_COMMIT.slice(0, 12);

/** A plain version text as shown: only `[A-Za-z0-9._+-]`, at most 64 characters, never "unknown". */
export function plainVersion(version: string | null | undefined): string | null {
  if (typeof version !== "string") return null;
  const v = version.trim();
  return /^[A-Za-z0-9._+-]{1,64}$/.test(v) && v !== "unknown" ? v : null;
}

function tuple(parts: string[]): [number, number, number] | null {
  if (parts.length !== 3) return null;
  const nums: number[] = [];
  for (const p of parts) {
    if (!/^\d+$/.test(p)) return null;
    const n = Number(p);
    if (!Number.isSafeInteger(n) || n > 4294967295) return null;
    nums.push(n);
  }
  return nums as [number, number, number];
}

function cmp(a: [number, number, number], b: [number, number, number]): number {
  for (let i = 0; i < 3; i++) {
    if (a[i]! !== b[i]!) return a[i]! - b[i]!;
  }
  return 0;
}

/** The first three runs of digits in `v`, as the connector's `refused_version` reads it. */
function loose(v: string): [number, number, number] | null {
  const runs = v.split(/[^0-9]+/).filter((x) => x !== "");
  if (runs.length === 0) return null;
  const n = (i: number) => {
    if (i >= runs.length) return 0;
    const parsed = Number(runs[i]);
    return Number.isSafeInteger(parsed) ? parsed : 4294967295;
  };
  return [n(0), n(1), n(2)];
}

/** Why an OpenClaw version is not supported, from the version text alone. */
export function openclawProblem(
  version: string | null | undefined,
): "openclaw_too_new" | "openclaw_too_old" | "openclaw_unreadable" | null {
  const v = plainVersion(version);
  if (v === null) return "openclaw_unreadable";
  const firstRefused: [number, number, number] = [2026, 11, 13];
  const looseV = loose(v);
  if (looseV !== null && cmp(looseV, firstRefused) >= 0) return "openclaw_too_new";
  const core = v.split(/[-+ ]/)[0] ?? "";
  const number = tuple(core.split("."));
  if (number === null) return "openclaw_unreadable";
  const supported = OPENCLAW_SUPPORTED.split(".").map(Number) as [number, number, number];
  if (cmp(number, supported) < 0) return "openclaw_too_old";
  if (cmp(number, supported) > 0) return "openclaw_too_new";
  // The supported release itself is fine; with a suffix (`2026.11.3-beta.1`)
  // it is not a reviewed release, so never send the person back to an older one.
  return v === OPENCLAW_SUPPORTED ? null : "openclaw_too_new";
}

/** The `version_problem` of a found runtime, from the backend's field or (an older answer) its values. */
export function versionProblemOf(f: {
  runtime: "openclaw" | "hermes";
  version: string | null;
  verdict: string;
  problem?: string;
  versionProblem?: VersionProblem;
}): VersionProblem | null {
  if (f.versionProblem) return f.versionProblem;
  if (f.problem !== undefined) return null;
  if (f.runtime === "openclaw") {
    if (f.verdict === "not_supported") return openclawProblem(f.version);
    if (f.verdict === "unknown") return "openclaw_unreadable";
    return null;
  }
  if (f.runtime === "hermes" && (f.verdict === "not_supported" || f.verdict === "unknown")) {
    return plainVersion(f.version) !== null ? "hermes_unsupported" : "hermes_unreadable";
  }
  return null;
}

/** The version problem a `connector doctor` `runtime_release` line names (`unreviewed_refused`). */
export function releaseProblem(runtime: string, version: unknown, reason?: unknown): VersionProblem | null {
  if (reason !== undefined) return null;
  const v = typeof version === "string" ? version : null;
  if (runtime === "openclaw") return openclawProblem(v);
  if (runtime === "hermes") return plainVersion(v) !== null ? "hermes_unsupported" : "hermes_unreadable";
  return null;
}

/** Dee's app words: a title and a text, word for word. */
export function unsupportedVersionWords(problem: VersionProblem, version: string | null | undefined): { title: string; text: string } {
  const found = plainVersion(version);
  const supported = OPENCLAW_SUPPORTED;
  switch (problem) {
    case "openclaw_too_new":
      return {
        title: "Batonly can't share this version of OpenClaw yet",
        text: `You have OpenClaw ${found ?? "unknown"}. Batonly works with OpenClaw ${supported}. Nothing was changed. You can still use a friend's agent: open "Use a friend's agent".`,
      };
    case "openclaw_too_old":
      return {
        title: "This version of OpenClaw is too old to share",
        text: `You have OpenClaw ${found ?? "unknown"}. Batonly works with OpenClaw ${supported}. Install ${supported}, not the newest one, then press "Check again".`,
      };
    case "openclaw_unreadable":
      return {
        title: "Batonly can't tell which version of OpenClaw this is",
        text: `Batonly works with OpenClaw ${supported}. It couldn't read the version on this computer. Press "Check again".`,
      };
    case "hermes_unsupported":
      if (found !== null) {
        return {
          title: "Batonly can't share this version of Hermes yet",
          text: `You have Hermes ${found}. Batonly works with Hermes at commit ${HERMES_SUPPORTED}. Nothing was changed. You can still use a friend's agent: open "Use a friend's agent".`,
        };
      }
      return {
        title: "Batonly can't tell which version of Hermes this is",
        text: `Batonly works with Hermes at commit ${HERMES_SUPPORTED}. It couldn't read the version on this computer. Press "Check again".`,
      };
    case "hermes_unreadable":
      return {
        title: "Batonly can't tell which version of Hermes this is",
        text: `Batonly works with Hermes at commit ${HERMES_SUPPORTED}. It couldn't read the version on this computer. Press "Check again".`,
      };
  }
}
