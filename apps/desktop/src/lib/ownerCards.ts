/**
 * The owner's window, sorted by whose hand each card is in (C46, #1447): "In your hand", "With your agent",
 * "Finished today". Pure: it takes the approvals the app already reads and the connector's `activity.list`, and
 * gives the rows with their words. Every word is Dee's (C46, 13 to 15 Dec); nothing a friend wrote is ever more than
 * text here, and the components render it as text only.
 *
 * Where the words come from:
 * - The card's name is `card_name`, which the connector adds (C46 part 1, #1656): the name the shared agent's card
 *   shows, never the skill's code. Without it the row shows no card name.
 * - The person is `personName` (the one place), from `requester_typed_name` and `requester_kind`.
 */

import { SIGN_IN_NEEDS_ATTENTION } from "./boxSetup";
import { personName, type PersonName } from "./personName";

export const IN_YOUR_HAND = "In your hand";
export const WITH_YOUR_AGENT = "With your agent";
export const FINISHED_TODAY = "Finished today";
/** All three groups empty: this one line stands in their place. */
export const NO_CARDS = "No cards right now. When a friend passes one, it shows here.";
export const WAITING_FOR_YOU = "Waiting for you";
export const OPEN = "Open";
export const STOP = "Stop";
export const DONE = "Done";
export const STOPPED = "Stopped";
export const WHAT_YOUR_AGENT_OFFERS = "What can friends ask for?";
export const YOU = "You";
export const YOUR_AGENT = "Your agent";

/** What a row of "In your hand" needs from an approval (the connector's `PendingApproval`, plus C46's members). */
export interface ApprovalLike {
  task_id: string;
  text: string;
  parts?: { type: string; name?: string | null }[];
  card_name?: string | null;
  /** Version 1's task ID, the same on every version of one card (C89; the connector's `card_id`). */
  card_id?: string | null;
  /** Which version of the card this task is, from 1. */
  version?: number | null;
  requester_kind?: string | null;
  requester_typed_name?: string | null;
}

/** One of the connector's `ActivityTask`s, as far as these rows read it. */
export interface ActivityTaskLike {
  task_id: string;
  state: string;
  reason?: string | null;
  box_probe_failed?: boolean;
  /** When the connector received the pass (`created_at`; every task has it). */
  created_at?: string | null;
  started_at?: string | null;
  ended_at?: string | null;
  spend_cap_usd?: string | null;
  wall_clock_cap_s?: number | null;
  card_name?: string | null;
  card_id?: string | null;
  version?: number | null;
  requester_kind?: string | null;
  requester_typed_name?: string | null;
}

export interface ActivityLike {
  running?: ActivityTaskLike[];
  recent?: ActivityTaskLike[];
}

export interface HandRow {
  taskId: string;
  person: PersonName;
  cardName: string | null;
  /** What the friend wrote, as the connector shows it (hidden characters as markers). */
  text: string;
  /** The names of the files attached, if any (no counts). */
  files: string[];
}

export interface AgentRow {
  taskId: string;
  person: PersonName;
  cardName: string | null;
  /** "since 14:20": when the agent took the card; null before it did. */
  since: string | null;
}

export const START_CHECK_FAILED = "Batonly couldn’t check that your agent was safe to share, so this card didn’t start.";

export interface StartNotice {
  dismiss: () => void;
  report: () => void;
}

export interface FinishedRow {
  taskId: string;
  person: PersonName;
  cardName: string | null;
  mark: typeof DONE | typeof STOPPED;
  /** Beside "Done": "12 min". A stopped card shows no time. */
  took: string | null;
  /** Under a stopped card's name, only where the code knows the cause. */
  cause: string | null;
  startCheckFailed?: boolean;
}

export interface OwnerGroups {
  hand: HandRow[];
  agent: AgentRow[];
  finished: FinishedRow[];
}

const who = (t: { requester_typed_name?: string | null; requester_kind?: string | null }) =>
  personName({ typedName: t.requester_typed_name, kind: t.requester_kind });

const cardOf = (t: { card_name?: string | null }) => (t.card_name?.trim() ? t.card_name : null);

function ms(t: string | null | undefined): number | null {
  if (!t) return null;
  const n = Date.parse(t);
  return Number.isFinite(n) ? n : null;
}

/** "since 14:20", in the app's clock form (the web view's locale); no date (a card is never with the agent that long). */
export function sinceText(startedAt: string | null | undefined, locale?: string): string | null {
  const t = ms(startedAt);
  if (t === null) return null;
  return `since ${new Date(t).toLocaleTimeString(locale, { hour: "numeric", minute: "2-digit" })}`;
}

const MINUTE = 60;
const HOUR = 3600;
const DAY = 86400;

/**
 * The short form beside "Done": "under 1 min", "1 min", "12 min", "1 hr", "3 hr", "1 day", "2 days". C24's start and
 * end (when the agent took the card to when it ended, card.md § Times on a card) and the rounding of the friend's
 * page's "Done in 3 minutes." (`tookText`, tested against it): to the nearest whole minute, hour or day, under half a
 * minute "under". Not a finite non-negative number: null.
 */
export function tookShort(seconds: number | null | undefined): string | null {
  if (typeof seconds !== "number" || !Number.isFinite(seconds) || seconds < 0) return null;
  const minutes = Math.round(seconds / MINUTE);
  if (minutes < 1) return "under 1 min";
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.round(seconds / HOUR);
  if (hours < 24) return `${hours} hr`;
  const days = Math.round(seconds / DAY);
  return days === 1 ? "1 day" : `${days} days`;
}

/**
 * "US$0.50" from the task's own cap ("0.50"), which the grant at admission takes from its one named constant. Only
 * whole cents: a cap that would need rounding has no line.
 */
function usd(cap: string | null | undefined): string | null {
  const m = cap ? /^(\d+)(?:\.(\d{1,2}))?$/.exec(cap) : null;
  if (!m) return null;
  return `US$${m[1]}.${(m[2] ?? "").padEnd(2, "0")}`;
}

/**
 * Whether the card certainly never started because sharing was paused (C61, Dee 17 Dec): the connector ended it
 * `CANCELED` with `sharing_paused`, it carries the time it was received, and it has no start time (a task that
 * started always has one, and a resubmitted one keeps it). Anything less is "cannot tell": the stopped line stays.
 */
export function pausedBeforeStart(t: ActivityTaskLike): boolean {
  return (
    t.state === "TASK_STATE_CANCELED" &&
    t.reason === "sharing_paused" &&
    typeof t.created_at === "string" &&
    t.created_at !== "" &&
    (t.started_at === undefined || t.started_at === null)
  );
}

/**
 * The cause line under a stopped card, only for a cause the code knows (the reason the connector set; see the
 * table in the PR). Any other reason: null, and "Stopped" stands alone.
 */
export function causeLine(t: ActivityTaskLike): string | null {
  const p = who(t);
  switch (t.reason) {
    case "canceled_by_provider":
      return "You stopped it.";
    case "cap_spend": {
      const figure = usd(t.spend_cap_usd);
      return figure ? `Stopped at the ${figure} limit for one card.` : null;
    }
    case "cap_wall_clock": {
      const s = t.wall_clock_cap_s;
      return typeof s === "number" && s > 0 && s % 60 === 0
        ? `Stopped at the ${s / 60}-minute limit for one card.`
        : null;
    }
    case "approval_denied":
      return "You declined it.";
    case "approval_timeout":
      return `Went back to ${p.inside} after a day.`;
    case "canceled_by_requester":
      return `${p.capital} took it back.`;
    case "sharing_paused":
      // A card that never started says so, and nothing else (no way forward in the list); one that did start, or
      // that cannot be told, keeps the stopped line.
      if (pausedBeforeStart(t)) return "Sharing was paused, so this card did not start.";
      return "Your agent stopped before it finished.";
    case "interrupted":
      return "Your agent stopped before it finished.";
    case "sign_in_required":
      return SIGN_IN_NEEDS_ATTENTION;
    // "Stopped because your AI key didn't work.", "Stopped because Batonly couldn't check what AI models cost.",
    // "Stopped because your agent couldn't look things up online.", "Stopped when you removed …" and "Stopped when
    // … left." have no code of their own yet: `key_*` are mostly the friend's key (Mode 2), and `peer_unpaired` is
    // the same for a removal and a leaving. "Stopped" stands alone for them.
    default:
      return null;
  }
}

function sameLocalDay(a: number, b: number): boolean {
  const x = new Date(a);
  const y = new Date(b);
  return x.getFullYear() === y.getFullYear() && x.getMonth() === y.getMonth() && x.getDate() === y.getDate();
}

/**
 * The newest version of each card (C89): a card is one card however many times the friend asked for a change, so
 * only its newest version is shown, in the group it is in now. Tasks with no `card_id` (or no `version`) stand alone.
 */
function newestVersions(lists: readonly (readonly { card_id?: string | null; version?: number | null }[])[]): Map<string, number> {
  const newest = new Map<string, number>();
  for (const list of lists) {
    for (const t of list) {
      if (typeof t.card_id !== "string" || t.card_id === "" || typeof t.version !== "number") continue;
      newest.set(t.card_id, Math.max(newest.get(t.card_id) ?? 0, t.version));
    }
  }
  return newest;
}

/** The three groups at `now`. */
export function ownerGroups(
  approvals: readonly ApprovalLike[],
  activity: ActivityLike | null | undefined,
  now: number,
  locale?: string,
): OwnerGroups {
  const newest = newestVersions([approvals, activity?.running ?? [], activity?.recent ?? []]);
  const older = (t: { card_id?: string | null; version?: number | null }) =>
    typeof t.card_id === "string" && typeof t.version === "number" && t.version < (newest.get(t.card_id) ?? 0);
  const hand = approvals.filter((a) => !older(a)).map((a) => ({
    taskId: a.task_id,
    person: who(a),
    cardName: cardOf(a),
    text: a.text,
    files: (a.parts ?? [])
      .filter((p) => p.type === "file" && typeof p.name === "string" && p.name.trim() !== "")
      .map((p) => p.name as string),
  }));
  const agent = (activity?.running ?? []).filter((t) => !older(t)).map((t) => ({
    taskId: t.task_id,
    person: who(t),
    cardName: cardOf(t),
    since: sinceText(t.started_at, locale),
  }));
  const finished: FinishedRow[] = [];
  const open = new Set([...(activity?.running ?? []).map((t) => t.task_id), ...approvals.map((a) => a.task_id)]);
  for (const t of activity?.recent ?? []) {
    const end = ms(t.ended_at);
    if (end === null || !sameLocalDay(end, now)) continue;
    // A card taken up again (a resubmitted interruption) is shown once, where it is now.
    if (open.has(t.task_id)) continue;
    // An earlier version of a card is not a card of its own: its newest version stands for it, wherever that is.
    if (older(t)) continue;
    // A pass refused at the door never was in anyone's hand: only a declined or timed-out one was (the owner's).
    if (t.state === "TASK_STATE_REJECTED" && t.reason !== "approval_denied" && t.reason !== "approval_timeout") continue;
    const done = t.state === "TASK_STATE_COMPLETED";
    const startCheckFailed = t.state === "TASK_STATE_FAILED" && t.reason === "runtime_error" && t.box_probe_failed === true;
    const start = ms(t.started_at);
    finished.push({
      taskId: t.task_id,
      person: who(t),
      cardName: cardOf(t),
      mark: done ? DONE : STOPPED,
      took: done && start !== null ? tookShort((end - start) / 1000) : null,
      cause: startCheckFailed ? START_CHECK_FAILED : done ? null : causeLine(t),
      ...(startCheckFailed ? { startCheckFailed: true } : {}),
    });
  }
  return { hand, agent, finished };
}

/** No card in any group. */
export const allEmpty = (g: OwnerGroups) => g.hand.length + g.agent.length + g.finished.length === 0;
