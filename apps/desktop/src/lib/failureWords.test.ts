import { existsSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { failureFor, failureDetails, startErrorCode, startFailure } from "./failure";
import { FAILURE_WORDS, RESERVED_AGENT, reservedAgentWords, INVITE_CLOCK_MINUTES, INVITE_HOURS, INVITE_LINKS_MAX, ownCause, ownFix, ownWords, type Probe, type WordsEntry } from "./failureWords";
import { saveErrorText } from "./aiKey";
import { chooseErrorText } from "./hermesPick";
import { pairFailedText } from "./reverify";
import { againErrorText, flowErrorText, removeErrorText, restartErrorText } from "./shareFlow";
import { keyErrorText, setupErrorText } from "./shareSetup";

// #1452 (C51): every documented refusal that can reach the sharing screens or a friend's card has an entry in
// FAILURE_WORDS, and every entry that is not silent or worded elsewhere has words (Dee's). Entries without words are
// empty `OPEN_` constants: the "has words" test below fails while any is empty.

const DOC = new URL("../../../../docs/protocol/errors.md", import.meta.url);
const SRC = new URL("../", import.meta.url);

/** The sections of errors.md whose codes can reach those screens, with the rows each section takes (`only`, a prefix, for a mixed table). */
const SECTIONS: { heading: string; only?: string }[] = [
  { heading: "## Pairing" },
  { heading: "## Task reasons", only: "mode3_" }, // the three that tell the person to type a command today (Dee, 15 Dec)
  { heading: "## Invite (handshake 3)" },
  { heading: "## Service codes (B only)" },
  { heading: "## Share setup codes (B only, Phase 2B)" },
  { heading: "## Share detection codes (B only, Phase 2B)", only: "share_hermes_" },
  { heading: "## OpenClaw reserved agent IDs (B only, C51)" },
  { heading: "## Sharer pairing codes (app, Phase 2B)" },
  { heading: "## Friends' cards on the owner's key (B only, C16)" },
  { heading: "## The owner's notices about friends' cards (B only, C16 part 4)" },
];

function section(md: string, heading: string): string {
  const start = md.indexOf(`\n${heading}\n`);
  expect(start, heading).toBeGreaterThan(-1);
  const rest = md.slice(start + heading.length + 2);
  const end = rest.indexOf("\n## ");
  return end < 0 ? rest : rest.slice(0, end);
}

function documentedCodes(): string[] {
  const md = readFileSync(DOC, "utf8");
  const out = new Set<string>();
  for (const s of SECTIONS) {
    for (const m of section(md, s.heading).matchAll(/^\| `([a-z0-9_.]+)` \|/gm)) {
      const code = m[1] as string;
      if (s.only === undefined || code.startsWith(s.only)) out.add(code);
    }
  }
  return [...out].sort();
}

/** Each probe's sentence for a code, and for a code nobody has words for (the function's own unknown line). */
const PROBES: Record<Probe, (code: string) => string> = {
  setup: (c) => setupErrorText({ code: c }),
  key: (c) => keyErrorText({ code: c }),
  flow: (c) => flowErrorText({ code: c }),
  again: (c) => againErrorText({ code: c }),
  restart: (c) => restartErrorText({ code: c }),
  choose: (c) => chooseErrorText(c),
  aiKey: (c) => saveErrorText({ code: c }, "save"),
  pairFailed: (c) => pairFailedText({ code: c, params: undefined, role: "show" }),
};
const NOBODY = "zz_nobody_has_words_for_this";

const entries = Object.entries(FAILURE_WORDS) as [string, WordsEntry][];
const own = entries.filter(([, e]) => "words" in e) as [string, Extract<WordsEntry, { words: unknown }>][];

describe("the failure words table covers the documented codes (C51)", () => {
  it("has an entry for every documented code in scope, and no entry for a code the doc does not have", () => {
    const codes = documentedCodes();
    expect(codes.length).toBeGreaterThan(60);
    for (const c of codes) expect(FAILURE_WORDS, `no entry for ${c}`).toHaveProperty([c]);
    for (const [c] of entries) expect(codes, `${c} is not a documented code in scope`).toContain(c);
  });

  it("lists its entries by code, sorted", () => {
    const keys = Object.keys(FAILURE_WORDS);
    expect(keys).toEqual([...keys].sort());
  });

  it("every code worded by a screen's function really gets a sentence from it", () => {
    for (const [c, e] of entries) {
      if (!("via" in e)) continue;
      const probe = PROBES[e.via];
      expect(probe(c), `${c} via ${e.via}`).not.toBe(probe(NOBODY));
    }
  });

  it("every code worded in a file is still there", () => {
    for (const [c, e] of entries) {
      if (!("screen" in e)) continue;
      const url = new URL(e.screen, SRC);
      expect(existsSync(url), `${c}: ${e.screen}`).toBe(true);
      expect(readFileSync(url, "utf8"), `${c}: ${e.screen} lacks ${e.has}`).toContain(e.has);
    }
  });

  it("every silent code says why the person is shown nothing", () => {
    for (const [c, e] of entries) {
      if ("silent" in e) expect(e.silent.length, c).toBeGreaterThan(10);
    }
  });

  it("every entry with its own words says where it reaches the person and what they can do (for Dee)", () => {
    for (const [c, e] of own) {
      expect(e.where.length, `${c} where`).toBeGreaterThan(10);
      expect(e.can.length, `${c} can`).toBeGreaterThan(5);
    }
  });

  // Fails while an OPEN_ constant is empty: the words come from Dee, and nobody else writes them.
  it("every entry with its own words has a cause", () => {
    const open = own.filter(([, e]) => e.words.cause.trim() === "").map(([c]) => c);
    expect(open, `codes still waiting for Dee's words: ${open.join(", ")}`).toEqual([]);
  });

  it("the words name no command, no code and no 'ask for help' alone", () => {
    for (const [c, e] of own) {
      for (const text of [e.words.title ?? "", e.words.cause, ...Object.values(e.words.variants ?? {})]) {
        if (text === "") continue;
        expect(text, c).not.toMatch(/`|\bbatonly (pair|connector|agent|invite|service|doctor|setup)\b|\bthe connector\b| --[a-z]/i);
        expect(text, c).not.toContain(c);
        expect(text.replace(/ask for help\.?/gi, "").trim().length, `${c}: "ask for help" alone`).toBeGreaterThan(20);
      }
    }
  });

  it("the figures in the link sentences are the code's own (pairing/invite.rs)", () => {
    const rs = readFileSync(new URL("../../../../crates/batonly-core/src/pairing/invite.rs", import.meta.url), "utf8");
    expect(rs).toContain(`pub const TOKENS_PER_DEVICE: u32 = ${INVITE_LINKS_MAX};`);
    expect(rs).toContain(`pub const LIFETIME_SECS: i64 = ${INVITE_HOURS} * 60 * 60;`);
    expect(rs).toContain(`pub const CLOCK_SLACK_SECS: i64 = ${INVITE_CLOCK_MINUTES} * 60;`);
  });
});

describe("Dee's owner words, exactly (C51, 15 Dec)", () => {
  const cause = (c: string) => ownCause(c, { who: "Sam", Who: "Sam" });
  it("the setup and the link", () => {
    expect(cause("share_openclaw_changed")).toBe("OpenClaw changed since Batonly last looked, so nothing was set up. Pick it again.");
    expect(cause("share_hermes_not_set_up")).toBe("Sharing isn't set up on this computer yet. Open “My agent” and choose “Turn sharing on” first.");
    expect(cause("key_rotation_running")).toBe(
      "This computer's key change isn't finished, so no link was made. Open Settings and finish it under “This computer's key”, then copy the link again.",
    );
    expect(ownFix("key_rotation_running")).toEqual({ fix: null, copy: false, button: "Open Settings" });
    expect(cause("invite.too_many_links")).toBe("You have 20 invite links waiting to be opened, the most at one time. Each one runs out after 24 hours. No link was made.");
    expect(cause("invite.clock_off")).toBe("This computer's clock is more than 5 minutes off. No link was made. Set the date and time right, then copy the link again.");
    expect(cause("invite.not_connected")).not.toContain("connector");
    expect(cause("invite.relay_refused")).toBe("Batonly's server didn't make a link just now. Try again in a moment.");
    expect(cause("friends_check_too_soon")).toBe("Batonly checked a moment ago. Try again in half a minute.");
  });
  it("Copy details only where the owner cannot fix it alone, with the buttons Dee names", () => {
    for (const c of ["peer_file_unreadable", "bad_relay", "invite.not_kept"]) expect(ownFix(c), c).toEqual({ fix: "try_again", copy: true, button: null });
    for (const c of ["service_bad_path", "service_config_invalid"]) {
      expect(ownFix(c), c).toEqual({ fix: "check_again", copy: true, button: null });
      expect(failureFor(c).title, c).toBe("Sharing couldn't start");
      expect(failureFor(c).fix.label, c).toBe("Check again");
      expect(failureFor(c).unknown, c).toBe(true); // Copy details is offered
    }
    expect(ownFix("service_runtime_refused")).toEqual({ fix: "copy_details", copy: true, button: null });
    expect(failureFor("service_runtime_refused").fix.label).toBe("Copy details");
    for (const c of ["share_detect_busy", "bad_name", "invite.stopped", "service_root_refused"]) expect(ownFix(c)?.copy, c).toBe(false);
  });
  it("friends_check_busy and friends_not_served have no sentence, by Dee's word", () => {
    for (const c of ["friends_check_busy", "friends_not_served"]) expect(FAILURE_WORDS[c], c).toHaveProperty("silent");
  });
  it("the three Mode 3 refusals have a form for each case", () => {
    expect(ownCause("mode3_needs_own_device", { who: "X", Who: "X" }, "this_device")).toContain("this computer hasn't marked X as yours. Mark it here");
    expect(ownCause("mode3_needs_own_device", { who: "X", Who: "X" }, "other_device")).toContain("the mark shows here only after that.");
    expect(ownCause("mode3_needs_own_device", { who: "X", Who: "X" })).toContain("the two haven't both been marked as yours");
    expect(ownCause("mode3_mismatch")).toBeNull(); // needs the device's name
  });
});

describe("a code's own words reach the screens (C51)", () => {
  const table: Record<string, WordsEntry> = {
    a_code: { words: { cause: "{Who} stopped; ask {who}.", variants: { v: "Variant of {who}." } }, where: "somewhere here", can: "do it" },
    open_code: { words: { cause: "" }, where: "somewhere here", can: "do it" },
  };
  it("gives the cause with the name, or nothing while a name is needed and missing", () => {
    expect(ownWords("a_code", { who: "Sam", Who: "Sam" }, null, table)).toEqual({ cause: "Sam stopped; ask Sam." });
    expect(ownWords("a_code", { who: "Sam", Who: "Sam" }, "v", table)).toEqual({ cause: "Variant of Sam." });
    expect(ownWords("a_code", { who: "Sam", Who: "Sam" }, "nope", table)?.cause).toBe("Sam stopped; ask Sam.");
    expect(ownWords("a_code", null, null, table)).toBeNull();
    expect(ownWords("a_code", { who: "{who}", Who: "{Who}" }, null, table)?.cause).toBe("{Who} stopped; ask {who}."); // never expanded twice
  });
  it("an empty entry, a silent one and a code that is not in the table give nothing", () => {
    expect(ownWords("open_code", null, null, table)).toBeNull();
    expect(ownWords("constructor")).toBeNull();
    expect(ownCause("invite.bad_proof")).toBeNull();
    expect(ownCause(null)).toBeNull();
    expect(ownFix("constructor")).toBeNull();
  });
  it("a code with Dee's words shows them in the boxes and the screens' lines, and has no 'unknown' line", () => {
    expect(failureFor("share_detect_busy").cause).toBe("Batonly is still looking. Try again in a moment.");
    expect(failureFor("share_detect_busy").unknown).toBe(false);
    expect(flowErrorText({ code: "share_detect_busy" })).toBe("Batonly is still looking. Try again in a moment.");
    expect(setupErrorText({ code: "bad_name" })).toContain("Change it in Settings");
    expect(againErrorText({ code: "service_not_set_up" })).toContain("choose “Turn sharing on”");
    expect(chooseErrorText("share_hermes_no_such_row")).toBe("That Hermes program isn't there any more. Look again, then pick one.");
    expect(failureFor("some_new_code_zz").unknown).toBe(true);
    expect(failureFor("some_new_code_zz").fix.action).toBe("copy_details");
  });
});

describe("agent_id_reserved: an agent of the owner's own has a name Batonly keeps (C51, Dee 15 Dec)", () => {
  const RH = "One of your OpenClaw agents is named “rh-notes”. Batonly keeps names that start with “rh-” for the copies it makes for your friends. Give that agent another name in OpenClaw, then check again.";
  it("says it with the name when the log gave a clean one, in both forms", () => {
    expect(reservedAgentWords("agent_id_reserved.rh-notes")?.cause).toBe(RH);
    expect(reservedAgentWords("agent_id_reserved.mode3")?.cause).toBe(
      "One of your OpenClaw agents is named “mode3”. Batonly keeps that name for its own use. Give that agent another name in OpenClaw, then check again.",
    );
    expect(reservedAgentWords("agent_id_reserved.rh-notes")?.title).toBe("Sharing can't start yet");
  });
  it("says it without the name when there is none, and never prints a name that is not a reserved ID", () => {
    const bare =
      "One of your OpenClaw agents has a name that starts with “rh-”. Batonly keeps those names for the copies it makes for your friends. Give that agent another name in OpenClaw, then check again.";
    for (const c of [RESERVED_AGENT, "agent_id_reserved.", "agent_id_reserved.notes", "agent_id_reserved.RH-x", "agent_id_reserved.rh-<b>", `agent_id_reserved.rh-${"a".repeat(70)}`]) {
      expect(reservedAgentWords(c)?.cause, c).toBe(bare);
    }
    expect(reservedAgentWords("agent_id_reservedX")).toBeNull();
    expect(reservedAgentWords("start_failed")).toBeNull();
    expect(reservedAgentWords(null)).toBeNull();
  });
  it("the start error carries the name after a dot, and the box has Dee's title and buttons", () => {
    expect(startErrorCode({ code: "agent_id_reserved", agent: "rh-notes" })).toBe("agent_id_reserved.rh-notes");
    expect(startErrorCode({ code: "agent_id_reserved" })).toBe("agent_id_reserved");
    const f = startFailure("agent_id_reserved.rh-notes", "keep_sharing");
    expect(f.title).toBe("Sharing can't start yet");
    expect(f.cause).toBe(RH);
    expect(f.fix).toEqual({ action: "check_again", label: "Check again" }); // whatever the screen asks, it is Dee's button
    expect(f.unknown).toBe(true); // "Copy details" is offered
    expect(failureDetails(f.code)).toBe("Batonly stopped at: agent_id_reserved.rh-notes");
  });
  it("the sentence in the table needs a name: without one a screen's line falls back to its unknown line", () => {
    expect(ownCause("agent_id_reserved")).toBeNull();
  });
});

describe("failureFor with a name, and an entry's own button (C51)", () => {
  it("a sentence that needs the other device's name is known when the screen gives it", () => {
    const withName = failureFor("mode3_not_own_device", { forms: { who: "Studio", Who: "Studio" } });
    expect(withName.unknown).toBe(false);
    expect(withName.cause).toContain("Studio hasn't marked this computer as yours");
    expect(failureFor("mode3_not_own_device").unknown).toBe(true);
    expect(failureFor("mode3_needs_own_device", { forms: { who: "S", Who: "S" }, variant: "this_device" }).cause).toContain("Mark it here");
  });
  it("an entry with a button of its own keeps it", () => {
    const f = failureFor("key_rotation_running");
    expect(f.fix).toEqual({ action: "open_settings", label: "Open Settings" });
    expect(failureFor("key_rotation_running", { fix: "keep_sharing" }).fix.label).toBe("Open Settings");
  });
});
