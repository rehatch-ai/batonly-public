/**
 * C44 part 3a (#1445): the main window's one way in to sharing, "My agent" while nobody has access yet
 * (`MyAgentStart.svelte`, C46's `emptyAgent`). It finds and checks the agent here, in `main`, and only reads: what
 * widens is pressed in the `sharing` window or, until part 3b, in today's setup dialog, which keeps its system
 * questions. Dee's words only (13 to 15 Dec).
 */
import { RUNTIME_LABEL, shareable, type DetectView, type FoundRuntime, type ShareRuntime } from "./shareSetup";
import { failureFor, type Failure } from "./failure";
import { failureCode } from "./vitals";
import { unsupportedVersionWords, versionProblemOf, type VersionProblem } from "./versionWords";

export { CHECK_AGAIN } from "./checkWords";

export const NO_AGENT_TITLE = "No agent found on this computer";
export const NO_AGENT_TEXT = "Batonly lends an agent you already run with OpenClaw or Hermes. Set one up, then check again.";
export const NO_AGENT_LINE = "Have Claude Code or Codex? Choose Set up sharing at the side.";
/** The one place where the owner may pick the program by hand (acceptance: only where Batonly found none). */
export const SHOW_WHERE = "Show Batonly where it is";

/** The program is there, with no agent ready in it. Batonly does not set the program up: no setup button. */
export function notSetUpTitle(runtime: ShareRuntime): string {
  return `${RUNTIME_LABEL[runtime]} isn't set up yet`;
}
export function notSetUpText(runtime: ShareRuntime): string {
  return `There's nothing to share until ${RUNTIME_LABEL[runtime]} is set up on this computer.`;
}

/** Said only once the finding has taken a second; nothing before, nothing when it passes. */
export const LOOKING = "Looking for your agent…";
export const LOOKING_AFTER_MS = 1000;

export const NO_CARDS = "No tasks yet. Your friend's tasks will show here.";
export const OFFERS = "Share my agent";

export const OFF_LINE = "Sharing is off. Nobody can pass you a card until you turn it on.";
export const TURN_ON = "Turn sharing on";

export const LINUX_LINK = "How to set it up";

/** When both programs are ready, the screen opens with the first of this order (the docs name it). */
export const PROGRAM_ORDER: readonly ShareRuntime[] = ["openclaw", "hermes"];

/**
 * Where "My agent" stands.
 * - `ready`: sharing runs; the offer screen is in the `sharing` window.
 * - `new`: a program with an agent is ready and Batonly's sharing is not set up. No screen of its own (Dee): until
 *   part 3b its button opens today's setup dialog.
 * - `box`: the box setup-once flow is complete (Claude Code or Codex signed in for sharing) and sharing is not set up
 *   yet: the same button opens "Share your agent" without needing OpenClaw or Hermes.
 * - `box_finish`: a box setup record exists but is legacy/incomplete (no program yet): "Set up sharing once" shows
 *   "Continue" to finish it, never the OpenClaw/Hermes fallback.
 * - `off`: set up, and the owner turned it off.
 * - `unsupported`: a program is there, and its version is one Batonly does not support yet (A0b, #68): Dee's words
 *   name the version found and the one that works, with "Check again" and no setup button.
 * - `not_set_up`: a program is there with no agent ready in it for a reason other than its version (for example a
 *   trust check that refused it).
 * - `none`: no program found.
 * - `failed`: a read failed: the one C50 screen with the cause and "Check again".
 */
export type MyAgentState =
  | { at: "ready" }
  | { at: "new"; runtime: ShareRuntime }
  | { at: "box" }
  | { at: "box_finish" }
  | { at: "off" }
  | { at: "unsupported"; runtime: ShareRuntime; problem: VersionProblem; version: string | null; title: string; text: string }
  | { at: "not_set_up"; runtime: ShareRuntime }
  | { at: "none" }
  | { at: "failed"; failure: Failure };

/** What the state is read from. Each only reads; `detect` starts the agent programs to ask their version. */
export interface MyAgentReads {
  /** Sharing runs, is starting, or can't be told (today's door opens the sharing view then). */
  running: () => Promise<boolean>;
  /** Set up, with no service running. */
  setUpOff: () => Promise<boolean>;
  /** Box setup completed (box-setup.json): read only; absent in older callers/tests means false. */
  boxReady?: () => Promise<boolean>;
  /** A readable box setup record needs finishing (legacy record without `program`). */
  boxNeedsFinish?: () => Promise<boolean>;
  detect: () => Promise<DetectView>;
}

/** The first program of `PROGRAM_ORDER` in `list`. */
export function firstInOrder(list: readonly { runtime: ShareRuntime }[]): ShareRuntime | null {
  return PROGRAM_ORDER.find((r) => list.some((f) => f.runtime === r)) ?? null;
}

/** The first found entry of `PROGRAM_ORDER` in `list`. */
export function firstFoundInOrder(list: readonly FoundRuntime[]): FoundRuntime | null {
  const r = firstInOrder(list);
  return r === null ? null : (list.find((f) => f.runtime === r) ?? null);
}

export async function readMyAgent(reads: MyAgentReads): Promise<MyAgentState> {
  try {
    if (await reads.running()) return { at: "ready" };
    if (reads.boxNeedsFinish && (await reads.boxNeedsFinish())) return { at: "box_finish" };
    if (await reads.setUpOff()) return { at: "off" };
    if (reads.boxReady && (await reads.boxReady())) return { at: "box" };
    const view = await reads.detect();
    // Set up already (here or from the command line) with no service running: today's "Turn sharing on" path.
    if (view.setUp || view.existing) return { at: "off" };
    const ready = firstInOrder(shareable(view.found));
    if (ready) return { at: "new", runtime: ready };
    const there = firstFoundInOrder(view.found);
    if (!there) return { at: "none" };
    const problem = versionProblemOf(there);
    if (problem) {
      const words = unsupportedVersionWords(problem, there.version);
      return { at: "unsupported", runtime: there.runtime, problem, version: there.version, ...words };
    }
    return { at: "not_set_up", runtime: there.runtime };
  } catch (e) {
    return { at: "failed", failure: failureFor(failureCode(e), { fix: "check_again" }) };
  }
}
