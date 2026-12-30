import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { CHECK_AGAIN, CHECK_CODES, CODEX_INSTALLED_LINE, checkWords, mixedSettings, mixedSettingsText, removableSettings, removeFailedText, unsetSettings } from "./checkWords";

function section(md: string, heading: string): string {
  const start = md.indexOf(heading);
  expect(start, heading).toBeGreaterThan(-1);
  const rest = md.slice(start + 3);
  const end = rest.indexOf("\n## ");
  return end < 0 ? rest : rest.slice(0, end);
}

// Every code `connector doctor --json` can report: the table of "Connector doctor
// codes" and `subscription_login_warning`, which "Connector warnings" documents
// (doctor.rs `CODES` keeps the same five, and the count is checked below).
function docCodes(): string[] {
  const md = readFileSync(new URL("../../../../docs/protocol/errors.md", import.meta.url), "utf8");
  const rows = (sec: string) => [...sec.matchAll(/^\| `([a-z0-9_]+)` \|/gm)].map((m) => m[1] as string);
  const codes = rows(section(md, "## Connector doctor codes"));
  expect(codes.length).toBeGreaterThan(0);
  expect(rows(section(md, "## Connector warnings"))).toContain("subscription_login_warning");
  return [...codes, "subscription_login_warning"];
}

describe("check words", () => {
  it("has a sentence for every doctor code in the protocol doc, and no extra", () => {
    const codes = docCodes();
    for (const c of codes) expect(CHECK_CODES, `no sentence for ${c}`).toContain(c);
    for (const c of CHECK_CODES) expect(codes, `${c} is not in the doc`).toContain(c);
  });

  it("says Dee's words when the copies wait for OpenClaw (item 963), as connector doctor does", () => {
    const line =
      "Sharing started before OpenClaw was ready, so the copies of your agent for your friends aren't in use. Your friends can't pass cards until they are.";
    expect(checkWords("copies_not_taken_in")).toBe(line);
    const rust = readFileSync(new URL("../../../../crates/batonly-connector/src/daemon/doctor.rs", import.meta.url), "utf8");
    expect(rust).toContain(JSON.stringify(line));
  });

  it("says the gateway is not answering with the retry only while the copies wait (C99, Dee)", () => {
    const plain =
      "OpenClaw isn't answering yet. If it was just started, it may still be starting: wait a moment, then check again. If it stays like this, start OpenClaw again.";
    const retry =
      "OpenClaw isn't answering, so the cards your friends pass wait until it does. If it was just started, it may still be starting: wait a moment, then check again. If it stays like this, start OpenClaw again. Batonly tries again by itself every 2 minutes.";
    expect(checkWords("openclaw_gateway_not_answering")).toBe(plain);
    expect(checkWords("openclaw_gateway_not_answering", { copies_retry: "true" })).toBe(retry);
    expect(checkWords("openclaw_gateway_not_answering", { copies_retry: "false" })).toBe(plain);
    // The connector names the same parameter, and its retry sentence is the line's last one.
    const rust = readFileSync(new URL("../../../../crates/batonly-connector/src/runtime/openclaw/doctor.rs", import.meta.url), "utf8");
    expect(rust).toContain('pub const COPIES_RETRY_PARAM: &str = "copies_retry";');
    expect(rust).toContain('"Batonly tries again by itself every {} minutes."');
  });

  it("the terminal step (C72) says the Codex line in the app's words", () => {
    const rust = readFileSync(new URL("../../../../crates/batonly-cli/src/connector_openclaw.rs", import.meta.url), "utf8");
    expect(rust).toContain(JSON.stringify(CODEX_INSTALLED_LINE));
  });

  it("covers as many codes as the doctor reports", () => {
    const rust = readFileSync(new URL("../../../../crates/batonly-connector/src/daemon/doctor.rs", import.meta.url), "utf8");
    const m = /pub const CODES: &\[&str\] = &\[([^\]]*)\];/.exec(rust);
    const n = (m?.[1] ?? "").split(",").filter((x) => x.trim() !== "").length;
    expect(n).toBeGreaterThan(0);
    // A size check, not a name check: when the doctor list grows, the doc rows and sentences must grow with it.
    expect(n).toBe(docCodes().length);
  });

  it("every code gives a plain sentence with no code, path or program text", () => {
    for (const c of docCodes()) {
      const s = checkWords(c, { runtime: "hermes", status: "unreviewed_refused", peer: "x" });
      expect(s.length).toBeGreaterThan(20);
      expect(s).not.toContain(c);
      // Item 1039 (Dee): the two stop messages name the setting in the file, by her words.
      const names = c === "windows_copies_refused" || c === "shared_openclaw_model";
      expect(s).not.toMatch(names ? /`|--|\bunreviewed\b/ : /[_`]|--|\bunreviewed\b/);
    }
  });

  it("says Dee's words for the Windows stop messages and the missing OpenClaw account (item 1039), as the connector does", () => {
    const rust = readFileSync(new URL("../../../../crates/batonly-connector/src/daemon/config.rs", import.meta.url), "utf8");
    const doctor = readFileSync(new URL("../../../../crates/batonly-connector/src/daemon/doctor.rs", import.meta.url), "utf8");
    expect(rust).toContain(JSON.stringify(checkWords("windows_copies_refused")));
    expect(rust).toContain(JSON.stringify(checkWords("shared_openclaw_model")));
    expect(doctor).toContain(JSON.stringify(checkWords("openclaw_no_account")));
  });

  it("words each runtime release status and names the runtime", () => {
    const w = (runtime: string, status: string) => checkWords("runtime_release", { runtime, version: "1", status });
    expect(w("hermes", "reviewed")).toContain("Hermes");
    expect(w("openclaw", "unreviewed_allowed")).toContain("OpenClaw");
    expect(w("openclaw", "unreviewed_refused")).toContain("won't share OpenClaw for now");
    expect(new Set([w("hermes", "reviewed"), w("hermes", "unreviewed_allowed"), w("hermes", "unreviewed_refused")]).size).toBe(3);
  });

  it("does not echo the peer or version params", () => {
    expect(checkWords("peer_key_unusable", { peer: "Mia's laptop" })).not.toContain("Mia");
    expect(checkWords("runtime_release", { runtime: "hermes", version: "9.9.9", status: "reviewed" })).not.toContain("9.9.9");
  });

  it("names a device only when the caller gives an isolated label", () => {
    expect(checkWords("peer_key_unusable", { peer: "x" }, { deviceName: "\u201cMia\u2019s laptop\u201d" })).toContain("Mia");
    expect(checkWords("peer_key_unusable", { peer: "Mia" })).toContain("one of your paired devices");
    expect(checkWords("peer_key_unusable", {}, { deviceName: "  " })).toContain("one of your paired devices");
  });

  it("words an unknown status and runtime plainly", () => {
    expect(checkWords("runtime_release", { runtime: "other", status: "new" })).toContain("Your agent program");
    expect(checkWords("runtime_release", { runtime: "other", status: "new" })).toContain("could not tell");
  });

  it("settings OpenClaw's setup left get Dee's line, singular or plural, and Codex installed its own (#1516)", () => {
    const w = (p: Record<string, string>) => checkWords("openclaw_settings_refused", { plugins: "", others: "0", ...p });
    expect(w({ removable: "tools.profile", others: "1" })).toBe(
      "A new OpenClaw setup turns on a setting that Batonly won't share an agent next to. This is normal after setting up OpenClaw, and Batonly hasn't changed anything.",
    );
    expect(w({ removable: "plugins.entries.codex", plugins: "codex" })).toContain("turns on a setting");
    expect(w({ removable: "plugins.entries.codex,tools.profile", plugins: "codex", others: "1" })).toBe(
      "A new OpenClaw setup turns on some settings that Batonly won't share an agent next to. This is normal after setting up OpenClaw, and Batonly hasn't changed anything.",
    );
    // A non-interactive onboard (2026.11.3) also leaves skills.install: offered with the Codex entry.
    expect(w({ removable: "plugins.entries.codex,skills.install", plugins: "codex", others: "1" })).toBe(
      "A new OpenClaw setup turns on some settings that Batonly won't share an agent next to. This is normal after setting up OpenClaw, and Batonly hasn't changed anything.",
    );
    expect(removableSettings({ removable: "plugins.entries.codex,skills.install" })).toEqual([
      "plugins.entries.codex",
      "skills.install",
    ]);
    // Codex installed: only its line, even with other settings refused too.
    expect(w({ codex_installed: "true", plugins: "codex", others: "1", removable: "" })).toBe(CODEX_INSTALLED_LINE);
    // Nothing removable: #1495's line as before; unknown names are never offered.
    expect(w({ removable: "", plugins: "codex" })).toContain("the settings of its Codex plugin");
    expect(removableSettings({ removable: "tools.profile,wizard,<b>" })).toEqual(["tools.profile"]);
    expect(removableSettings(undefined)).toEqual([]);
  });

  it("names a mixed set in the agreed words: removable rest and one exact command per other setting", () => {
    const p = {
      removable: "skills.install",
      unset:
        "plugins.entries.codex,agents.defaults.models.openrouter/anthropic/claude-haiku-5.5",
      plugins: "codex",
      others: "1",
      codex_installed: "false",
    };
    const expected = [
      "OpenClaw has settings that apply to every agent on it, and Batonly won't share an agent next to them. Batonly hasn't changed anything.",
      "First remove these yourself, by typing each line in a terminal:",
      "openclaw config unset plugins.entries.codex",
      "openclaw config unset agents.defaults.models.openrouter/anthropic/claude-haiku-5.5",
      "This changes OpenClaw for all your agents, and Batonly keeps no copy of these, so note their values first.",
      'Then press "Check again", and Batonly can remove the rest for you: skills.install. Or share from a separate OpenClaw.',
    ].join("\n");
    expect(checkWords("openclaw_settings_refused", p)).toBe(expected);
    expect(mixedSettingsText(p)).toBe(expected);
    expect(mixedSettings(p)).toEqual({
      ours: ["skills.install"],
      theirs: ["plugins.entries.codex", "agents.defaults.models.openrouter/anthropic/claude-haiku-5.5"],
    });
    // Unknown or malformed names are never echoed; a name that looks like markup is left out.
    expect(unsetSettings({ unset: "wizard,<b>,agents.defaults.models.a/b,plugins.entries.codex" })).toEqual([
      "wizard",
      "agents.defaults.models.a/b",
      "plugins.entries.codex",
    ]);
    expect(unsetSettings(undefined)).toEqual([]);
    // Codex installed keeps its own message, even with a mixed-looking line.
    expect(checkWords("openclaw_settings_refused", { ...p, codex_installed: "true" })).toBe(CODEX_INSTALLED_LINE);
    // Without both parts it is not mixed: the old lines stay.
    expect(checkWords("openclaw_settings_refused", { removable: "skills.install", plugins: "codex", others: "1" })).toBe(
      "A new OpenClaw setup turns on a setting that Batonly won't share an agent next to. This is normal after setting up OpenClaw, and Batonly hasn't changed anything.",
    );
    expect(checkWords("openclaw_settings_refused", { unset: "tools.allow", plugins: "", others: "1" })).toContain(
      "Remove them in OpenClaw, or share from a separate OpenClaw, then check again.",
    );
  });

  it("a failed removal names what stays, as #1495's line does (#1516)", () => {
    expect(removeFailedText(["tools.profile"])).toBe(
      "Batonly couldn't remove the setting, and OpenClaw is as it was. Try again, or remove it in OpenClaw yourself, then check again: one other setting.",
    );
    expect(removeFailedText(["plugins.entries.codex", "tools.profile"])).toBe(
      "Batonly couldn't remove the settings, and OpenClaw is as it was. Try again, or remove them in OpenClaw yourself, then check again: the settings of its Codex plugin, and one other setting.",
    );
  });

  it("names OpenClaw's refused plugin settings in plain words (#1495)", () => {
    const w = (plugins: string, others: string) => checkWords("openclaw_settings_refused", { plugins, others });
    const both = w("anthropic,codex", "2");
    expect(both).toContain("the settings of its Anthropic and Codex plugins, and 2 other settings");
    expect(both).toContain("Batonly hasn't changed anything.");
    expect(both).not.toMatch(/[_`]|plugins\.entries|openclaw config/);
    expect(w("codex", "0")).toContain("the settings of its Codex plugin.");
    expect(w("", "1")).toContain("one other setting.");
    // Anything but a plain ID is left out, never echoed.
    expect(w("<b>x</b>,memory-core", "0")).toContain("its memory-core plugin");
    expect(w("<b>x</b>", "0")).not.toContain("<b>");
    expect(w("", "0")).toContain("some settings");
  });

  it("falls back plainly for an unknown code", () => {
    expect(checkWords("brand_new")).toContain("needs a look");
  });

  it("offers one action", () => {
    expect(CHECK_AGAIN).toBe("Check again");
  });
});
