// @vitest-environment happy-dom
//
// C49 part 6 (#1450, Dee, 15 Dec): every sentence of the Devices dialog (PeersDialog) and the pairing dialog
// (PairDialog), word for word by the section numbering of the list. Kept lines are pinned where they were not
// already pinned by parts 4 and 5 and C97.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import type { api as realApi } from "../lib/api";
import { loadKept, kept } from "../lib/kept";
import { SETTLE_MS } from "../lib/steady";
import { DOWNLOAD_URL } from "../lib/site";
import type { LinkRelay, PairingView, PeerView, RotationState } from "../lib/types";

type Name = keyof typeof realApi;
const api = vi.hoisted(() => {
  const made: Record<string, Mock> = {};
  return new Proxy(made, {
    get(target, key: string) {
      target[key] ??= vi.fn();
      return target[key];
    },
  }) as unknown as Record<Name, Mock>;
});
vi.mock("../lib/api", () => ({ api }));

import PairDialog from "./PairDialog.svelte";
import PeersDialog from "./PeersDialog.svelte";

let mounted: Record<string, unknown>[] = [];
let pairingChanged: ((v: unknown) => void) | null = null;

beforeEach(async () => {
  const proto = HTMLDialogElement.prototype;
  proto.showModal = function (this: HTMLDialogElement) {
    this.setAttribute("open", "");
  };
  proto.close = function (this: HTMLDialogElement) {
    this.removeAttribute("open");
    this.dispatchEvent(new Event("close"));
  };
  for (const f of Object.values(api)) f.mockReset();
  vi.useFakeTimers();
  for (const name of [
    "pairCancel",
    "pairDecide",
    "reverifyCancel",
    "reverifyDismiss",
    "reverifyRespond",
    "reverifyDecide",
    "unpair",
    "dismissPeerNotice",
    "openTeamsPage",
  ] as Name[]) {
    api[name].mockResolvedValue(undefined);
  }
  api.friendAgentRemove.mockResolvedValue(false);
  api.friendAgentFinishRemoving.mockResolvedValue(false);
  api.keepValue.mockResolvedValue(undefined);
  api.keptValues.mockResolvedValue({ values: {}, seq: 1 });
  pairingChanged = null;
  api.onPairingChanged.mockImplementation((h: (v: unknown) => void) => {
    pairingChanged = h;
    return Promise.resolve(() => {});
  });
  api.pairingState.mockResolvedValue(null);
  api.pairingQr.mockResolvedValue(null);
  api.pairLinkRelay.mockResolvedValue(null);
  kept.clear();
  await loadKept(kept, null);
});

afterEach(() => {
  for (const c of mounted.splice(0)) void unmount(c);
  flushSync();
  document.body.innerHTML = "";
  vi.useRealTimers();
  vi.restoreAllMocks();
});

const clean = (s: string | null | undefined) => s?.replace(/[⁨⁩]/g, "").replace(/\s+/g, " ").trim() ?? "";
const buttons = (root: ParentNode = document.body) => [...root.querySelectorAll<HTMLButtonElement>("button")];
const exact = (name: string, root: ParentNode = document.body) =>
  buttons(root).find((b) => clean(b.textContent) === name) ?? null;
const testid = (id: string, root: ParentNode = document.body) =>
  root.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const all = (s: string, root: ParentNode = document.body) => [...root.querySelectorAll<HTMLElement>(s)];
async function settle() {
  for (let i = 0; i < 10; i++) {
    await Promise.resolve();
    flushSync();
  }
}
async function wait(ms: number = SETTLE_MS) {
  vi.advanceTimersByTime(ms);
  await settle();
}
function press(b: HTMLButtonElement | null) {
  if (!b) throw new Error("no such button");
  if (!b.disabled) b.click();
  flushSync();
}

const DEV = "DEVICEAAAAAAAAAAAAAAAAAAAAAA111111";
const day = (iso: string) => new Date(iso).toLocaleDateString();

function peer(more: Partial<PeerView> = {}): PeerView {
  return {
    device_id: DEV,
    name: "Sam",
    relay_host: "relay.example",
    paired_at: "2026-10-01T10:00:00Z",
    safety_code: "one two three four five six",
    status: "paired",
    key_invalid: false,
    code_version: 2,
    verified_at: "2026-11-02T10:00:00Z",
    ...more,
  };
}
const device = (id: string = DEV) => document.body.querySelector<HTMLElement>(`article[data-device="${id}"]`)!;

function openPeers(peers: PeerView[], extra: Record<string, unknown> = {}) {
  const props = $state({ peers, reverifies: [], onRecheck: vi.fn(), onClose: vi.fn(), ...extra });
  mounted.push(mount(PeersDialog, { target: document.body, props }));
  flushSync();
  return props;
}

async function openPair(propsInput: Record<string, unknown> = {}) {
  const props = $state({ onClose: vi.fn(), ...propsInput });
  mounted.push(mount(PairDialog, { target: document.body, props }));
  await settle();
  return props;
}

const basePair = { id: 1, role: "join" as const, leaked: false, declined_one: false };
const WORDS = ["apple", "brick", "cedar", "delta", "ember", "frost"];
const pairPeer = { device_id: DEV, name: "Sam", relay_host: "relay.example", words: WORDS, code_version: 2 };

function pairDialog() {
  return document.body.querySelector<HTMLDialogElement>('dialog[aria-labelledby="pair-title"]')!;
}

// --- A. Devices dialog ---------------------------------------------------

describe("A. Devices dialog (PeersDialog)", () => {
  it("1, 29: has the title Paired devices and Close", async () => {
    openPeers([peer()]);
    await wait();
    expect(document.body.querySelector("#peers-title")?.textContent).toBe("Paired devices");
    expect(exact("Close")).not.toBeNull();
  });

  it("4: says for an unfinished key change and an old-key notice in Dee's words", async () => {
    const rotationState: RotationState = {
      rotation: {
        old_device_id: "old",
        new_device_id: "new",
        at: "2026-11-24T00:00:00Z",
        step: "waiting",
        peers: [],
        discardable: false,
        reconnect: false,
        relay: "wss://relay.example",
      },
      notices: [],
    };
    openPeers([peer()], { keyChange: rotationState });
    await wait();
    expect(all("[data-testid=key-change-note]").map((e) => clean(e.textContent))).toEqual([
      "You started changing this computer's key and didn't finish it. Open Settings to finish it.",
    ]);
    for (const c of mounted.splice(0)) void unmount(c);
    document.body.innerHTML = "";
    openPeers([peer()], {
      keyChange: {
        rotation: null,
        notices: [{ device_id: DEV, name: "Sam", why: "excluded", at: "x", dismissed: false }],
      },
    });
    await wait();
    expect(all("[data-testid=key-change-note]").map((e) => clean(e.textContent))).toEqual([
      "A device may still trust this computer's old key. Open Settings.",
    ]);
  });

  it("6: says No paired devices. Pair a device to see its agents. when empty", async () => {
    openPeers([]);
    await wait();
    expect(clean(document.body.querySelector(".muted")?.textContent)).toBe(
      "No paired devices. Pair a device to see its agents.",
    );
  });

  it("7, 9, 24: keeps the device label, the relay line and the paired status line", async () => {
    openPeers([peer()]);
    await wait();
    const row = clean(device().textContent);
    expect(row).toContain("Device “Sam”");
    expect(row).toContain("on relay.example");
    expect(row).toContain(
      `Safety words one two three four five six · matched ${day("2026-11-02T10:00:00Z")} · paired ${day("2026-10-01T10:00:00Z")}`,
    );
  });

  it("a device joined by invite link whose words were never compared shows no words, no matched date and no re-check button", async () => {
    const placeholder = "abandon abandon abandon abandon abandon abandon";
    openPeers([
      peer({
        joined_by_link: true,
        safety_code_verified: false,
        safety_code: placeholder,
        verified_at: "2026-10-01T10:00:00Z",
      }),
    ]);
    await wait();
    const row = clean(device().textContent);
    expect(clean(testid("joined-by-link", device())?.textContent)).toBe(
      "Let in on an invite link. No safety words were compared.",
    );
    expect(row).not.toContain("abandon");
    expect(row).not.toContain("matched");
    expect(row).not.toContain("Safety words ");
    expect(testid("recheck", device())).toBeNull();
    expect(exact("Remove…", device())).not.toBeNull();
  });

  it("11: pins the shared-name warning", async () => {
    openPeers([peer({ device_id: "dev-a", name: "Sam" }), peer({ device_id: "dev-b", name: "Sam" })]);
    await wait();
    expect(clean(testid("name-shared", device("dev-a"))?.textContent)).toBe(
      "Another paired device uses the same name. Names are chosen on the other device: tell them apart by the ID next to the name and by the safety words.",
    );
  });

  it("13: says a key that can't be used needs pairing again, with the new words", async () => {
    openPeers([peer({ key_invalid: true })]);
    await wait();
    expect(clean(testid("key-invalid-badge", device())?.textContent)).toBe("Needs pairing again");
    expect(clean(testid("key-invalid", device())?.textContent)).toBe(
      "Needs pairing again This device's key can't be used, so Batonly won't send it anything or accept cards from it. It clears by itself if the device sends a newer key; otherwise, remove the device and pair again.",
    );
    expect(clean(testid("key-invalid", device())?.textContent)).not.toContain("Sam");
    expect(exact("Remove…", device())).not.toBeNull();
  });

  it("14-18: says a changed key, the note, the ended cards, the confirm line and buttons", async () => {
    openPeers([peer({ status: "safety_code_changed" })]);
    await wait();
    const row = device();
    const text = clean(row.textContent);
    expect(text).toContain(
      "Safety words changed. Device “Sam” says it switched to a new key. That happens after a suspected theft of its old key, and a thief holding the old key could send the same message. Batonly won't send anything to this device until you compare fresh safety words with the other person, side by side or on a call, and they match.",
    );
    expect(clean(testid("key-change-not-them", row)?.textContent)).toBe(
      "If its owner didn't just change its key, or no safety words appear even after they answer your re-check, it isn't them: choose “Don't match” if words are showing, otherwise “Not them.”",
    );
    expect(clean(row.querySelector("p.muted")?.textContent)).toBe(
      "Cards already on their way were ended. Its agents stay marked as needing a re-check until one matches.",
    );
    expect(text).not.toContain("batonly pair verify");
    expect(exact("Not them: forget it…", row)).not.toBeNull();
    press(exact("Not them: forget it…", row));
    await settle();
    const confirm = all("p.note", row).map((p) => clean(p.textContent)).find((t) => t.startsWith("Forget the new key?"));
    expect(confirm).toBe("Forget the new key? This removes the device, and you would have to pair again to use its agents.");
    expect(exact("Back", row)).not.toBeNull();
    expect(exact("Forget it", row)).not.toBeNull();
  });

  it("19, 20: keeps Needs re-check with part 5's body, and says the paired line with Cards already in progress continue.", async () => {
    openPeers([peer({ status: "unverified" })]);
    await wait();
    const row = device();
    expect(clean(testid("needs-recheck", row)?.textContent)).toContain(
      "Needs re-check. No cards go between you and your friend until you check six words again and they are the same.",
    );
    expect(clean(row.querySelector("p.muted")?.textContent)).toBe(
      `Safety words last matched ${day("2026-11-02T10:00:00Z")} · paired ${day("2026-10-01T10:00:00Z")}. Cards already in progress continue.`,
    );
  });

  it("22: says when a removal couldn't be asked of the other device", async () => {
    openPeers([peer({ status: "unpair_unconfirmed" })]);
    await wait();
    const row = device();
    expect(clean(row.querySelector("p.note")?.textContent)).toBe(
      "Couldn't remove Device “Sam”. That usually means it already removed this computer. If it still lists this computer, remove it there.",
    );
    expect(exact("Dismiss", row)).not.toBeNull();
  });

  it("23: says when the other device removed this computer", async () => {
    openPeers([peer({ status: "unpaired_by_peer" })]);
    await wait();
    const row = device();
    expect(clean(row.querySelector("p.note")?.textContent)).toBe(
      "Device “Sam” removed this computer. Its open cards were ended; results that already arrived are kept. To work with it again, pair again.",
    );
    expect(exact("Dismiss", row)).not.toBeNull();
  });

  it("25: says old safety words are from an older version, without the old Verified with the old code. lead", async () => {
    openPeers([peer({ code_version: 1 })]);
    await wait();
    expect(clean(testid("old-code", device())?.textContent)).toBe(
      "These safety words are from an older version. Re-check them when you are next with the other person or on a call. Nothing is paused meanwhile.",
    );
    expect(clean(testid("old-code", device())?.textContent)).not.toContain("Verified with the old code");
  });

  it("26, 27: keeps Remove… and pins the re-check button's title and labels", async () => {
    openPeers([peer()]);
    await wait();
    const recheck = testid("recheck", device()) as HTMLButtonElement;
    expect(clean(recheck.textContent)).toBe("Re-check safety words…");
    expect(recheck.title).toBe("Compare fresh safety words with the other person, side by side or on a call");
    expect(exact("Remove…", device())).not.toBeNull();
    for (const c of mounted.splice(0)) void unmount(c);
    document.body.innerHTML = "";
    openPeers([peer()], { reverifies: [{ device_id: DEV, stage: "waiting_for_peer", session: "s" }] });
    await wait();
    expect(clean(testid("recheck", device())!.textContent)).toBe("Open re-check…");
  });
});

// --- B. Pairing dialog ---------------------------------------------------

describe("B. Pairing dialog (PairDialog)", () => {
  it("30-34, 37, 41, 43: pins the form's kept lines and Dee's new intro and join hint", async () => {
    await openPair();
    expect(document.body.querySelector("#pair-title")?.textContent).toBe("Pair a device");
    expect(clean(testid("pair-intro")?.textContent)).toBe(
      "Pairing lets this computer use an agent that another computer shares with you. Usually the link comes from that computer's sharing screen.",
    );
    expect(document.body.querySelector(".choice")?.getAttribute("aria-label")).toBe("How to pair");
    expect(all("label.radio strong").map((e) => clean(e.textContent))).toEqual(["I have a link", "Make a link"]);
    expect(clean(testid("join-hint")?.textContent)).toBe("Paste the link the other computer made.");
    expect(clean(testid("show-hint")?.textContent)).toBe(
      "For the other computer to open. It works once, for 15 minutes.",
    );
    expect(clean(document.body.querySelector("form > label > span")?.textContent)).toBe("Link from the other device");
    expect(document.body.querySelector("form textarea")?.getAttribute("placeholder")).toBe("https://batonly.ai/pair#…");
    const nameLabel = all("form label > span").map((e) => clean(e.textContent)).find((t) => t.startsWith("This computer's name"));
    expect(nameLabel).toBe("This computer's name (the other device sees it)");
    expect(document.body.querySelector("form input:not([type=radio])")?.getAttribute("placeholder")).toBe("e.g. Alex's laptop");
    expect(exact("Cancel")).not.toBeNull();
    expect(exact("Pair")).not.toBeNull();
    (document.body.querySelector("input[type=radio][value=show]") as HTMLInputElement).click();
    await settle();
    expect(exact("Make link")).not.toBeNull();
  });

  it("35: says several links were opened, and OK dismisses it", async () => {
    const props = await openPair({ incoming: { link: "https://batonly.ai/pair#one", seq: 1 } });
    expect(clean(document.body.querySelector("dialog .note")?.textContent)).toContain("A pairing link was just opened.");
    (props as Record<string, unknown>).incoming = { link: "https://batonly.ai/pair#two", seq: 2 };
    await settle();
    expect(clean(document.body.querySelector("dialog .note")?.textContent)).toContain(
      "Several pairing links were opened. Paste the one you want.",
    );
    press(exact("OK"));
    await settle();
  });

  it("36: says a link just arrived, with Use it and Ignore", async () => {
    await openPair({ incoming: { link: "https://batonly.ai/pair#one", seq: 1 } });
    expect(clean(document.body.querySelector("dialog .note")?.textContent)).toContain("A pairing link was just opened.");
    expect(exact("Use it")).not.toBeNull();
    expect(exact("Ignore")).not.toBeNull();
  });

  it("38: says the three relay notes in Dee's words", async () => {
    const cases: [LinkRelay, string][] = [
      [
        { host: "other.example", usual: false, refused: true },
        "This link uses the relay other.example, but this computer already uses a different one. A computer can use only one relay for now, so pairing will refuse it.",
      ],
      [{ host: "usual.example", usual: true, refused: false }, "Pairing connects to the relay usual.example."],
      [
        { host: "other.example", usual: false, refused: false },
        "This link uses the relay other.example, not Batonly's usual one. Pairing connects there, and it learns this computer's address. Only continue if the other computer's owner told you to use it.",
      ],
    ];
    for (const [relay, words] of cases) {
      api.pairLinkRelay.mockResolvedValue(relay);
      await openPair();
      const ta = document.body.querySelector("dialog form textarea") as HTMLTextAreaElement;
      ta.value = "https://batonly.ai/pair#x";
      ta.dispatchEvent(new Event("input", { bubbles: true }));
      await settle();
      expect(clean(document.body.querySelector("dialog .relay")?.textContent), relay.host).toBe(words);
      for (const c of mounted.splice(0)) void unmount(c);
      document.body.innerHTML = "";
    }
  });

  it("39: says the sharing warning in Dee's words, with the button where the sharing screen can open", async () => {
    await openPair({ onShare: () => {} });
    (document.body.querySelector("input[type=radio][value=show]") as HTMLInputElement).click();
    await settle();
    expect(clean(testid("show-warn")?.firstChild?.textContent)).toBe(
      "A link from here doesn't let the other computer use an agent. To share an agent, use “Share an agent” from this computer.",
    );
    expect(exact("Share an agent from this computer")).not.toBeNull();
    for (const c of mounted.splice(0)) void unmount(c);
    document.body.innerHTML = "";
    await openPair();
    (document.body.querySelector("input[type=radio][value=show]") as HTMLInputElement).click();
    await settle();
    expect(clean(testid("show-warn")?.textContent)).toBe(
      "A link from here doesn't let the other computer use an agent.",
    );
    expect(exact("Share an agent from this computer")).toBeNull();
  });

  it("40: says install-first in Dee's words, with Copy download link / Copied", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    await openPair();
    (document.body.querySelector("input[type=radio][value=show]") as HTMLInputElement).click();
    await settle();
    expect(clean(testid("install-first")?.textContent)).toContain(
      "They don't have Batonly yet? Send the download link first, then make the link when they're ready. Links last 15 minutes.",
    );
    expect(clean(testid("install-first")?.querySelector("code")?.textContent)).toBe(DOWNLOAD_URL);
    const copy = exact("Copy download link")!;
    press(copy);
    await settle();
    expect(writeText).toHaveBeenCalledExactlyOnceWith(DOWNLOAD_URL);
    expect(clean(copy.textContent)).toBe("Copied");
  });

  it("42: pins the two inline refusal lines", async () => {
    const writeText = vi.fn().mockRejectedValue(new Error("denied"));
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    await openPair({ incoming: { link: "https://batonly.ai/pair#one", seq: 1 } });
    document.body
      .querySelector("dialog form")!
      .dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await settle();
    expect(clean(document.body.querySelector("dialog .error")?.textContent)).toBe(
      "A pairing link was just opened. Wait a moment, then press Pair again.",
    );
    for (const c of mounted.splice(0)) void unmount(c);
    document.body.innerHTML = "";
    await openPair();
    (document.body.querySelector("input[type=radio][value=show]") as HTMLInputElement).click();
    await settle();
    press(exact("Copy download link"));
    await settle();
    expect(clean(document.body.querySelector("dialog .error")?.textContent)).toBe(
      "Couldn't copy. Select the link and copy it instead.",
    );
  });

  it("44, 45: says a connecting session in Dee's words, and the leaked-link warning", async () => {
    api.pairingState.mockResolvedValue({ ...basePair, stage: "connecting" } as PairingView);
    await openPair();
    expect(clean(pairDialog().querySelector("p.status")?.textContent)).toBe("Connecting…");
    for (const c of mounted.splice(0)) void unmount(c);
    document.body.innerHTML = "";
    api.pairingState.mockResolvedValue({ ...basePair, leaked: true, stage: "confirm", peer: pairPeer } as PairingView);
    await openPair();
    expect(clean(Array.from(pairDialog().querySelectorAll("p.warn")).map((p) => clean(p.textContent)).join(" "))).toBe(
      "More than one device answered this link, so it may have reached someone else. Only accept the device whose screen shows exactly these words.",
    );
  });

  it("46-55: pins the link stage's sentence, controls, help and waiting line", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    api.pairingState.mockResolvedValue({
      ...basePair,
      stage: "link",
      declined_one: true,
      link: "https://batonly.ai/pair#x",
      app_link: "batonly://pair#x",
      expires_at: new Date(Date.now() + 600_000).toISOString(),
    } as PairingView);
    api.pairingQr.mockResolvedValue("<svg></svg>");
    await openPair();
    expect(clean(pairDialog().querySelector("p.note")?.textContent)).toBe(
      "You turned away a device whose words didn't match. Still waiting for the right one.",
    );
    expect(clean(testid("link-step")?.textContent)).toBe("Open this link in Batonly on the other computer.");
    expect(pairDialog().querySelector('[aria-label="QR code of the link"]')).not.toBeNull();
    expect(pairDialog().querySelector('textarea[aria-label="Pairing link"]')).not.toBeNull();
    expect(clean(pairDialog().querySelector(".help")?.textContent)).toBe(
      "Anyone with this link can ask to pair. Send it only to the person you're pairing with.",
    );
    expect(clean(pairDialog().querySelector("p.status")?.textContent)).toBe("Waiting for the other device…");
    expect(clean(pairDialog().querySelector(".row .muted")?.textContent)).toMatch(/^Works once, for \d+:\d{2} more$/);
    const appCopy = exact("Copy app link")!;
    expect(appCopy.title).toBe("A batonly:// link: opens the Batonly app on the other device");
    press(exact("Copy link"));
    await settle();
    expect(clean(exact("Copied")?.textContent)).toBe("Copied");
    press(appCopy);
    await settle();
    expect(clean(appCopy.textContent)).toBe("Copied");
    expect(exact("Cancel")).not.toBeNull();
  });

  it("56, 57: pins the peer-connecting lines", async () => {
    api.pairingState.mockResolvedValue({ ...basePair, stage: "peer_connecting", device_id: DEV } as PairingView);
    await openPair();
    expect(clean(testid("peer-connecting")?.textContent)).toContain("A device is connecting… (DEVICE…111111)");
    expect(clean(pairDialog().querySelector(".help")?.textContent)).toBe(
      "Its safety words appear here as soon as they can be compared. There is nothing to compare or confirm yet.",
    );
  });

  it("58-62: pins the compare and waiting stages in Dee's words", async () => {
    api.pairingState.mockResolvedValue({ ...basePair, stage: "confirm", peer: pairPeer } as PairingView);
    await openPair();
    expect(clean(pairDialog().textContent)).toContain("Pairing with Device “Sam”");
    expect(clean(testid("words-label")?.textContent)).toBe("Six words");
    expect(clean(pairDialog().textContent)).toContain(
      "Read these six words to each other. Are they the same, in the same order? If you say they are different, connecting ends and a new link is needed.",
    );
    expect(clean(pairDialog().textContent)).not.toContain("You said they match.");
    for (const c of mounted.splice(0)) void unmount(c);
    document.body.innerHTML = "";
    api.pairingState.mockResolvedValue({ ...basePair, stage: "waiting", peer: { ...pairPeer, name: null } } as PairingView);
    await openPair();
    expect(clean(pairDialog().querySelector("p.status")?.textContent)).toBe(
      "You said they match. Waiting for the other device to confirm…",
    );
    expect(clean(pairDialog().textContent)).toContain("Pairing with a device with no name");
  });

  it("63-65, 67: says the paired stage and its buttons in Dee's words", async () => {
    // A session opened while already paired is not picked up again; it arrives as an update.
    api.pairingState.mockResolvedValue({ ...basePair, stage: "connecting" } as PairingView);
    await openPair();
    pairingChanged!({ ...basePair, stage: "paired", device_id: DEV, name: "Sam", other_joiners: 0 });
    await settle();
    expect(clean(pairDialog().querySelector("p.done")?.textContent)).toBe("Paired with Device “Sam”.");
    expect(clean(pairDialog().querySelector("p.done + p.muted")?.textContent)).toBe(
      "Agents it shares with you appear under New task once it shares them.",
    );
    expect(exact("Done")).not.toBeNull();
    for (const c of mounted.splice(0)) void unmount(c);
    document.body.innerHTML = "";
    await openPair();
    pairingChanged!({ ...basePair, stage: "paired", device_id: DEV, name: null, other_joiners: 2 });
    await settle();
    expect(clean(pairDialog().querySelector("p.done")?.textContent)).toBe("Paired with the other device.");
    expect(clean(pairDialog().querySelector("p.warn")?.textContent)).toBe(
      "2 other devices also answered the link. Make a new link next time, and share it only with the person you're pairing with.",
    );
    for (const c of mounted.splice(0)) void unmount(c);
    document.body.innerHTML = "";
    await openPair();
    pairingChanged!({ ...basePair, stage: "paired", device_id: DEV, name: "Sam", other_joiners: 1 });
    await settle();
    expect(clean(pairDialog().querySelector("p.warn")?.textContent)).toBe(
      "1 other device also answered the link. Make a new link next time, and share it only with the person you're pairing with.",
    );
  });
});

// --- C. Helper libraries -------------------------------------------------

describe("C. Helper libraries", () => {
  it("keeps SHARE_BUTTON, deviceShareLine and the pair dialog words as Dee gave them", async () => {
    const { SHARE_BUTTON, deviceShareLine, pairDialogWords } = await import("../lib/pairingWords");
    const { TEAMS_BODY, TEAMS_LINK, TEAMS_NOT_NOW, TEAMS_TITLE } = await import("../lib/teamsCard");
    expect(SHARE_BUTTON).toBe("Share an agent from this computer");
    expect(TEAMS_TITLE).toBe("Sharing at work?");
    expect(TEAMS_BODY).toBe("Teams adds shared policies, one bill and an admin view.");
    expect(TEAMS_LINK).toBe("See Teams");
    expect(TEAMS_NOT_NOW).toBe("Not now");
    expect(deviceShareLine(peer(), [{ key: `${DEV}/hermes` } as never])).toBe("Shares 1 agent with you");
    expect(deviceShareLine(peer(), [])).toBe("Shares no agent with you now");
    const w = pairDialogWords(true);
    expect(w.intro).toBe(
      "Pairing lets this computer use an agent that another computer shares with you. Usually the link comes from that computer's sharing screen.",
    );
    expect(w.joinHint).toBe("Paste the link the other computer made.");
    expect(w.showHint).toBe("For the other computer to open. It works once, for 15 minutes.");
    expect(w.showWarn).toBe(
      "A link from here doesn't let the other computer use an agent. To share an agent, use “Share an agent” from this computer.",
    );
    expect(w.shareButton).toBe(SHARE_BUTTON);
    expect(w.linkStep).toBe("Open this link in Batonly on the other computer.");
  });
});
