// C106 (#1853; Tess, Mac, 17 Dec): the `sharing` window's screens asked `connector_start_error`, a `main`-only command,
// and the refusal was swallowed: a denied keychain prompt never reached them. Its capability file grants only the
// commands `windows::WINDOW_ONLY` gives it, so a screen of that window that calls any other command fails silently.
// This reads the screens (everything `SharingWindow.svelte` imports) and fails on a command they call that
// `capabilities/sharing.json` does not grant.

import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { describe, expect, it } from "vitest";

const read = (p: string) => readFileSync(p, "utf8");
const SRC = resolve("src");

/** The `.svelte` files `entry` imports, itself included, through relative imports of other `.svelte` files. */
function screens(entry: string): string[] {
  const seen = new Set<string>();
  const walk = (file: string) => {
    if (seen.has(file)) return;
    seen.add(file);
    for (const m of read(file).matchAll(/from\s+"(\.[^"]+\.svelte)"/g)) walk(resolve(dirname(file), m[1]!));
  };
  walk(entry);
  return [...seen];
}

/** `name: ...` properties of an API object file, each with its text up to the next property. */
function properties(file: string): Map<string, string> {
  const text = read(file);
  const starts = [...text.matchAll(/\n  (\w+):/g)];
  const out = new Map<string, string>();
  starts.forEach((m, i) => out.set(m[1]!, text.slice(m.index!, starts[i + 1]?.index ?? text.length)));
  return out;
}

const API_FILES: Record<string, string> = {
  api: `${SRC}/lib/api.ts`,
  shareFlowApi: `${SRC}/lib/shareFlowApi.ts`,
  shareSetupApi: `${SRC}/lib/shareSetupApi.ts`,
};
const PROPS = Object.fromEntries(Object.entries(API_FILES).map(([k, f]) => [k, properties(f)]));

/** The Rust commands a call `obj.method` reaches: its own `invoke("cmd")`, and those of the `api` methods its body calls. */
function commandsOf(obj: string, method: string, seen = new Set<string>()): Set<string> {
  const key = `${obj}.${method}`;
  const out = new Set<string>();
  if (seen.has(key)) return out;
  seen.add(key);
  const body = PROPS[obj]?.get(method);
  if (!body) return out;
  for (const m of body.matchAll(/invoke(?:<[^>]*(?:<[^>]*>[^>]*)*>)?\(\s*"([a-z_0-9]+)"/g)) out.add(m[1]!);
  for (const m of body.matchAll(/\b(api|shareFlowApi|shareSetupApi)\.(\w+)/g)) {
    for (const c of commandsOf(m[1]!, m[2]!, seen)) out.add(c);
  }
  return out;
}

function called(files: string[]): Map<string, string[]> {
  const out = new Map<string, string[]>();
  for (const f of files) {
    for (const m of read(f).matchAll(/\b(api|shareFlowApi|shareSetupApi)\.(\w+)/g)) {
      for (const c of commandsOf(m[1]!, m[2]!)) out.set(c, [...(out.get(c) ?? []), `${f.slice(SRC.length + 1)}: ${m[1]}.${m[2]}`]);
    }
  }
  return out;
}

const granted = (capability: string) =>
  new Set(
    (JSON.parse(read(capability)).permissions as string[])
      .filter((p) => p.startsWith("allow-"))
      .map((p) => p.slice("allow-".length).replaceAll("-", "_")),
  );

/**
 * Calls a shared screen makes only where it is not in the `sharing` window (a prop picks the branch): listed with the
 * reason, so a new one is a decision. `SixWordsSwitch` is also Settings' switch in `main`; in the `sharing` window
 * (`inSharing`) it calls `sharing_six_words` and `sharing_six_words_set`, which are granted.
 */
const MAIN_BRANCHES = ["six_words_state", "six_words_on", "sharing_open"].map((c) => `${c} (SixWordsSwitch.svelte, \`inSharing\` false)`);

describe("the sharing window's screens call only commands its capability grants", () => {
  const screensOfSharing = screens(`${SRC}/components/SharingWindow.svelte`);
  const calls = called(screensOfSharing);
  const allowed = granted(resolve("src-tauri/capabilities/sharing.json"));

  it("finds the screens and what they call (the reader works)", () => {
    expect(screensOfSharing.map((f) => f.split("/").pop())).toEqual(expect.arrayContaining(["SharingWindow.svelte", "ShareStart.svelte", "OfferScreen.svelte"]));
    expect(calls.has("sharing_turn_on")).toBe(true);
    expect(calls.has("offer_view")).toBe(true);
    // The new read this test was written for: the denied keychain prompt reaches ShareStart through it.
    expect(calls.has("sharing_start_error")).toBe(true);
    expect(calls.has("connector_start_error")).toBe(false);
  });

  it("no command a screen calls is missing from sharing.json", () => {
    const missing = [...calls.entries()]
      .filter(([c, who]) => !allowed.has(c) && !who.every((w) => w.startsWith("components/SixWordsSwitch.svelte") && MAIN_BRANCHES.some((b) => b.startsWith(c))))
      .map(([c, who]) => `${c} (${who.slice(0, 3).join("; ")})`);
    expect(missing).toEqual([]);
  });
});
