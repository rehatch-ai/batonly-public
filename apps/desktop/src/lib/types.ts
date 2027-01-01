// Mirrors crates/batonly-client/src/model.rs. Names follow docs/protocol/.

export type TaskState =
  | "TASK_STATE_SUBMITTED"
  | "TASK_STATE_AUTH_REQUIRED"
  | "TASK_STATE_WORKING"
  | "TASK_STATE_INPUT_REQUIRED"
  | "TASK_STATE_COMPLETED"
  | "TASK_STATE_FAILED"
  | "TASK_STATE_CANCELED"
  | "TASK_STATE_REJECTED";

export type DeliveryState = "sending" | "queued" | "delivered" | "acked" | "expired";

export type DisplayStatus =
  | "sending"
  | "waiting_for_b"
  | "delivered"
  | "not_delivered"
  | "queued_at_b"
  | "waiting_for_approval"
  | "working"
  | "needs_answer"
  | "done"
  | "failed"
  | "interrupted"
  /** FAILED at a cap or the model key's limit (cap_spend, cap_wall_clock, cap_turns, key_limit). */
  | "stopped_at_limit"
  | "canceled"
  /** approval_denied: the other person said no, before the start (REJECTED) or mid-task (FAILED). */
  | "declined_by_b"
  /** REJECTED for any other reason, and the A-local request_refused. ("declined" is retired.) */
  | "not_accepted";

export interface Caps {
  spend_usd?: string;
  wall_clock_s?: number;
  turns?: number;
}

export interface Skill {
  id: string;
  name: string;
  description: string;
  needs_approval: boolean;
}

export interface AgentSummary {
  key: string;
  peer_name: string;
  agent_id: string;
  name: string;
  description: string;
  runtime: string | null;
  skills: Skill[];
  /** How many of the card's skills are not in `skills` (bad id, or past 64): a count only. Absent when 0. */
  skills_dropped?: number;
  modes: number[];
  default_mode: number;
  max_caps: Caps;
  /** When the grant behind this offer expires (ms since the epoch); sending is refused from then. */
  grant_expires_at_ms: number | null;
  accepts_files: boolean;
  max_file_bytes: number;
  cancel_stops_runtime: boolean;
  /** #444: what a send with no skill takes in Modes 1 and 2, already resolved (ui-contract.md § 2.3). */
  plain_chat?: 'auto' | 'ask' | 'never';
  /** The loaded skill that made `plain_chat` stricter than the grant's own plain-chat policy. */
  plain_chat_limited_by?: string | null;
  /** The device's safety code changed and isn't confirmed yet: shown, but nothing can be sent. */
  unverified: boolean;
  /**
   * B's claim ("<B> says…") whether other people the agent is shared with can see this person's conversations;
   * B itself always can. Modes 1 and 2 only (no wording for Mode 3). Missing or unknown reads as "shared" (ui-contract.md § 2.3).
   */
  isolation: Isolation;
  /** How long B keeps this person's copy after access ends; per_requester only, null when unknown. */
  retention: Retention | null;
  /** B's claim, RFC 3339: when B deletes the conversations if the grant simply expires; null with no expiry or retention. */
  kept_until: string | null;
  /** B's copy of the agent (12 lowercase hex); per_requester only; null is no signal. */
  conversation_epoch: string | null;
  /**
   * Mode 3 between your own devices (mode3.md § 14), when the grant and the card both list Mode 3; absent when
   * they don't. `modes` holds 3 only while both are true; otherwise Mode 3 is shown as unavailable with
   * `mode3_needs_own_device` and which device hasn't marked the pair.
   */
  mode3_own_device?: Mode3OwnDevice;
  /**
   * Why the card's Mode 3 entry is not offered although the card and the grant both list Mode 3 (ui-contract.md
   * § 2.6.1): one fixed code per class of fault, never B's text. Absent or null: nothing to say. An open set: a
   * code you don't know reads as `card_sandbox_invalid`.
   */
  mode3_card_problem?: Mode3CardProblem | null;
  /**
   * The free tasks B gives this person on this agent (12q, ui-contract.md § 2.2 `starter`): the grant's `of` and
   * `spend_usd`, `used` from B's latest card. A hint: B's admission decides. Absent when there are none to show.
   */
  starter?: FreeTasks | null;
  /** The skill cards this agent offers (C53, card.md): untrusted text, shown as text only. Absent: none. */
  cards?: CardOffer[];
  /** The card's `card_revision`, which a pass names. */
  card_revision?: number;
}

/** One skill card (C53): its skill, its title and sentence, whether a file may go with it. */
export interface CardOffer {
  id: string;
  title: string;
  sentence: SentencePart[];
  allows_file: boolean;
}

/** Words of a card's sentence, or a gap the friend fills (`gap`: its hint; `word`: the owner's word in it). */
export interface SentencePart {
  text?: string;
  gap?: string;
  word?: string;
}

/** A pass carries its card (C53): `{gaps, card_revision}` for a first pass, `{change_of}` for a change. */
export interface CardPass {
  gaps?: string[];
  card_revision?: number;
  change_of?: string;
}

/** One attempt to join an owner's agent on an invite link (C53, ui-contract.md § 2.2.2). */
export interface InviteJoinView {
  owner: string;
  /** The owner's name from the link: untrusted, text only. */
  name: string | null;
  state: "waiting" | "joined" | "ended";
  code: string | null;
  pushed: boolean;
  may_ask_again: boolean;
}

/** An owner whose removal is not finished (C53: a file in use). */
export interface Removal {
  owner: string;
  unfinished: boolean;
}

/** `AgentSummary.starter`. */
export interface FreeTasks {
  used: number;
  of: number;
  /** Each free task's spend limit, USD as the grant writes it. */
  spend_usd: string;
}

/** `AgentSummary.mode3_card_problem` (ui-contract.md § 2.6.1). */
export type Mode3CardProblem =
  | "card_sandbox_missing"
  | "card_mode3_twice"
  | "card_sandbox_malformed"
  | "card_sandbox_invalid"
  | "card_image_invalid"
  | "card_egress_invalid"
  | "card_egress_duplicate"
  | "card_egress_too_many"
  | "card_resources_invalid";

/**
 * Synchronous failures of a Mode 3 `send_task`, nothing sent and no key minted (ui-contract.md § 2.6.1).
 * `params.field` names what is above the card, A's settings or A's approval, where it applies.
 */
export type Mode3SendCode =
  | "mode3_needs_own_device"
  | "mode3_not_approved"
  | "mode3_over_approval"
  | "platform_unsupported"
  | "resources_unsupported"
  | "egress_unavailable"
  | "confirm_battery";

/** Whether each device has marked the pair as its user's own. Each device says so for itself. */
export interface Mode3OwnDevice {
  /** This computer holds the pair as own-device (marked here, and verified with today's safety words). */
  this_device: boolean;
  /** The other device's latest verified card says it has marked this one. Shown as a state only: never a prompt. */
  other_device: boolean;
}

export type Isolation = "per_requester" | "shared";

export interface Retention {
  /** Days B keeps the copy after a revoke (default 0: deleted once its tasks drain). Unpairing deletes at once. */
  after_revoke_days: number;
  /** Days B keeps the copy after the grant expires (default 30). */
  after_expiry_days: number;
}

/** A notice about one of B's agents, until dismissed (ui-contract.md § 2.3). Codes, not words. */
export interface AgentNotice {
  /** "agent_became_shared"; an open set: ignore one you don't know. */
  code: string;
  /** For agent_became_shared: { device_id, agent_id }. */
  params: Record<string, string>;
  /** RFC 3339: when it arose. */
  at: string;
}

/** `params.missing` of `mode3_needs_own_device`: which device hasn't marked the pair. */
export type OwnDeviceMissing = "this_device" | "other_device" | "both";


/** Why a pair can't be marked as the user's own device now (`PeerView.own_device_blocked`). */
export type OwnDeviceBlocked =
  | "peer_unverified"
  | "peer_old_code"
  | "peer_key_unusable"
  | "peer_unpaired"
  | "pair_unreadable";

/** Where a pair stands. */
export type PeerStatus = "paired" | "unverified" | "safety_code_changed" | "unpaired_by_peer" | "unpair_unconfirmed";

/** One paired device (or a device that unpaired this one). */
export interface PeerView {
  device_id: string;
  name: string | null;
  relay_host: string;
  /** RFC 3339; for `unpaired_by_peer`, when that arrived; for `unpair_unconfirmed`, when the relay refused it. */
  paired_at: string;
  /** The six words last compared, space separated. Showing them again is not a re-check. */
  safety_code: string;
  /**
   * `unverified`: a re-check failed, didn't finish, or this computer's user
   * said the words don't match; nothing new runs until a re-check matches.
   */
  status: PeerStatus;
  /** For `safety_code_changed`: the device ID the new key replaces. */
  replaces?: string;
  /** Its pinned encryption key can't be used: nothing can be sent to it (`peer_key_unusable`) until it is unpaired and paired again, or it sends a newer key that can be used. */
  key_invalid: boolean;
  /** Paired on an invite link (C53), not with the six words. */
  joined_by_link?: boolean;
  /** Its words have been compared and matched. False for a device an invite link let in until a check matches. */
  safety_code_verified?: boolean;
  /** This computer's user marked the device as their own (mode3.md § 14). Only they set and withdraw it. */
  own_device?: boolean;
  /** The mark is in effect: marked, and the pair is verified with today's safety words. Mode 3 also needs the other device's mark. */
  own_device_held?: boolean;
  /** Why the pair can't be marked now, if it can't. */
  own_device_blocked?: OwnDeviceBlocked;
  /**
   * The mark was cleared for the user and not set again: by a device key change, by their "Doesn't match", or
   * (`not_saved`) the mark they set could not be saved, so it is not set.
   */
  own_device_cleared_by?: "key_rotation" | "no_match" | "not_saved";
  /** RFC 3339: since when the device has been marked (this computer's own-device history); absent when it isn't. */
  own_device_since?: string;
  /** How the words were made: 2 is today's way, 1 "verified with the old code" (re-check offered, nothing blocked), 0 for a notice row. */
  code_version?: number;
  /** RFC 3339: when this computer's user last said the words match; empty when no words were compared or for a notice row. */
  verified_at?: string;
}

export interface Attachment {
  path: string;
  name: string;
  size: number;
  /** base64url SHA-256, once uploaded. */
  sha256?: string;
}

/** An earlier task's files, for "Edit and send again" (src-tauri `restore_files`). */
export interface RestoredFiles {
  /** Present with the send to attach `available`; null when nothing can be. */
  token: string | null;
  /** Still where they were picked, with the contents that task sent. */
  available: Attachment[];
  /** Names of the ones that are gone (moved, deleted, a drive not connected). */
  missing: string[];
  /** Names of the ones that are there but aren't the file that was sent, or can't be checked. */
  changed: string[];
  /** A said no in the system dialog that asks whether to attach them again. */
  declined: boolean;
}

export interface Artifact {
  /** B's name for the artifact, as B sent it (untrusted: show as text only). */
  name: string;
  media_type: string;
  text?: string;
  local_path?: string;
  size: number;
  /**
   * The saved copy got `.txt` added because its extension was not on the results allow list or its name
   * failed a check (#605, ui-contract § Opening rule). Absent means false.
   */
  renamed?: boolean;
  /**
   * A result file that can no longer be downloaded: B's computer changed its device key or the pair was removed
   * before it was (#279, #958). Recorded on the task, so it survives a restart. Absent means false.
   */
  unavailable?: boolean;
}

export interface Usage {
  seq: number;
  is_final: boolean;
  wall_clock_s: number;
  turns: number;
  cost_usd?: string;
  cost_source: string;
  /**
   * Whose key paid (#284, ui-contract § 2.8): `requester` is A's own (Modes 2 and 3), `provider` is B's (Mode 1,
   * never A's spend). Absent (a backend or a saved view from before the field) or any other value means unknown.
   */
  payer?: "requester" | "provider" | "unknown";
  cap_hit?: string;
}

export interface TimelineEntry {
  at: string;
  /** `peer`: B's connector or runtime (not its agent); `system`: this app. */
  speaker: "me" | "agent" | "peer" | "system";
  text: string;
}

export interface TaskView {
  local_id: string;
  task_id: string | null;
  context_id: string;
  agent_key: string;
  agent_name: string;
  peer_name: string;
  skill_id: string | null;
  mode: number;
  /** A's own caps for this attempt (what a follow-up asks for again). */
  caps: Caps;
  /** B's effective caps from its newest event that carried them (#230); they only ever lower `caps`. */
  b_caps?: Caps | null;
  /** When B's wall clock for the task started (its first WORKING; a resubmission keeps the first attempt's). */
  wall_clock_started_at?: string | null;
  title: string;
  prompt: string;
  attachments: Attachment[];
  delivery: DeliveryState;
  state: TaskState | null;
  reason: string | null;
  waiting_on: string | null;
  /** RFC 3339: until about when the wait lasts, where B knows (payer_switch, runtime_busy); cleared with waiting_on. */
  waiting_until?: string | null;
  status_message: string | null;
  resubmittable: boolean | null;
  /** Interrupted: B's agent may still finish the lost turn by itself (#173). */
  runtime_may_continue?: boolean | null;
  /** While runtime_may_continue: until when (RFC 3339) A treats B's agent as possibly running the lost turn; an estimate (ui-contract.md § 2.5.1). */
  may_continue_until?: string | null;
  /** B moved the conversation to a fresh runtime context: the agent lost its earlier turns. Sticky; doesn't notify (ui-contract.md § 2.5.1; B side pending, CN-03). */
  context_restarted: boolean;
  /** The card's conversation_epoch when this task was sent (B's copy of the agent then); absent: unknown. */
  conversation_epoch?: string | null;
  /** The card's isolation when this task was sent; absent: unknown. */
  isolation?: Isolation | null;
  /** The grant this task was sent under (opaque); absent: unknown. */
  grant_id?: string | null;
  /** The local task this one follows up, in its conversation (#174). */
  follow_up_of?: string | null;
  /** Local ID of the attempt this one resubmits. */
  resubmit_of?: string | null;
  /**
   * "Free task `used` of `of`": B admitted this task, which A sent without a key, as one of its free tasks (12q,
   * ui-contract.md § 2.5.1 `starter`). The back end shows it only on a task A itself sent without a key. Absent for
   * any other task.
   */
  starter?: { used: number; of: number } | null;
  /**
   * This task is one A paid for in place of a free one (12q A3; ui-contract.md § 2.5.1): `of_task` is the free task it
   * sends again (absent for a new send A paid for because none was left); `auto` is true when A's setting "use my key
   * automatically" sent it, false when A chose it. A's own record: nothing B sends sets it.
   */
  paid_instead?: { of_task?: string | null; auto: boolean } | null;
  /**
   * Why "use my key automatically" did not pay for this refused free task: `daily_limit` (the rolling 24 h total
   * would be passed) or `not_sent` (the automatic send failed). A's own note; absent otherwise.
   */
  auto_pay_note?: "daily_limit" | "not_sent" | null;
  /** A newer attempt resubmits this one. */
  resubmitted?: boolean;
  artifacts: Artifact[];
  usage: Usage | null;
  /**
   * The provider's own (OpenRouter's) final figure for the keys A minted for this attempt, a decimal USD string like
   * `usage.cost_usd` (M2-05, ui-contract.md § 2.8). PRESENT = FINAL (the task ended and every key settled); absent
   * = not yet or never (the screen cannot tell which). Only Modes 2 and 3. Optional: absent before #647.
   */
  provider_figure?: string | null;
  timeline: TimelineEntry[];
  /** What A dropped or cut to keep the task within its limits (absent: nothing). */
  trimmed?: { timeline_entries?: number; artifacts?: number; texts?: number };
  results_dir: string | null;
  created_at: string;
  updated_at: string;
  /** Increases on every change; keep the highest when updates arrive out of order. */
  version: number;
  status: DisplayStatus;
  /** English label for status. Deprecated: label status in the front end (ui-contract.md § 1). */
  status_label: string;
  /** Data the reason's words need (ui-contract.md § 2.5.1); {} when none. Values are data, never words. */
  reason_params: ReasonParams;
  /** What A can do now, and why not (ui-contract.md § 2.5.8). */
  actions: TaskActions;
  /** When actions were computed; higher is newer, whatever the version. 0: from the task alone. */
  actions_rev: number;
  /** The task version actions were computed from (at least this view's version). */
  actions_version: number;
  /** A's Mode 3 state of the task (ui-contract.md § 2.6); absent for another mode and before any attempt. */
  mode3?: TaskMode3 | null;
}

/** `TaskView.mode3` (ui-contract.md § 2.6.5, § 2.6.6). Derived by A on each read. */
export interface TaskMode3 {
  /** A turn of this task runs in the sandbox now; its share of `power_status().running_turns`. */
  turn_running: boolean;
  /** The newest attempt's sandbox. */
  sandbox: Mode3Sandbox | null;
  /** The offer to run the task again in its kept sandbox. */
  wake_offer: Mode3WakeOffer | null;
  /**
   * What copy-out brought back. `files[].name` is A's own name for the saved file; `guest_name` and `failed[].name` are
   * the guest's text: show verbatim, never open as paths.
   */
  outputs: Mode3Outputs | null;
  /** Seconds the newest attempt's sandbox ran, measured by A. */
  sandbox_s: number;
  /** The same over the attempts recorded under this task (a resubmission is a new task: its figure starts again). */
  chain_sandbox_s: number;
}

export interface Mode3Sandbox {
  /**
   * An open set; an unknown value reads as `preparing`. `waiting_for_slot`: every sandbox slot of this computer is
   * taken (`slot_holders` says by which tasks) and the attempt starts when one comes free (ui-contract.md § 2.6.2).
   */
  state: "waiting_for_slot" | "preparing" | "running" | "stopping" | "kept" | "kept_for_inspection" | "gone";
  /** When a kept sandbox is destroyed (RFC 3339). */
  keep_until: string | null;
  /** For `waiting_for_slot`: the sandboxes that hold the slots. Empty in any other state. */
  slot_holders: Mode3SlotHolder[];
  /** For `waiting_for_slot`: when the wait ends the attempt (RFC 3339); null in any other state. */
  slot_wait_until: string | null;
  /** For `gone`: why the attempt ended, where the backend says so; null otherwise. An open set. */
  error_code: Mode3SandboxErrorCode | null;
}

/** A sandbox that holds one of this computer's sandbox slots while another task waits for one. */
export interface Mode3SlotHolder {
  /** The task the sandbox belongs to. */
  local_id: string;
  /**
   * `in_use`; `kept` (paused: resubmitting its task takes it, otherwise it is destroyed at `keep_until`); or
   * `kept_for_inspection` (paused for you to look at: no resubmission takes it, it is destroyed at `keep_until`).
   * An open set: an unknown value reads as `in_use`.
   */
  state: "in_use" | "kept" | "kept_for_inspection";
  /** When a kept sandbox is destroyed (RFC 3339); null for `in_use`. */
  keep_until: string | null;
}

/** `mode3_no_sandbox_slot`: no sandbox slot came free before `slot_wait_until`; the task can be resubmitted. */
export type Mode3SandboxErrorCode = "mode3_no_sandbox_slot";

export interface Mode3WakeOffer {
  offered_at: string | null;
  /** A turned on resubmission on wake: the app does it by itself. */
  auto: boolean;
  keep_until: string | null;
}

export interface Mode3Outputs {
  files: { name: string; size: number; guest_name: string | null; renamed: boolean }[];
  /** `why` is a code: too_many, timeout, total_too_large, too_large, ... */
  failed: { name: string; why: string }[];
  dropped: number;
  /** The attempt ended before the guest finished: the files are what `out/` held then. */
  partial: boolean;
}

/** `power_status()` (ui-contract.md § 2.6.4). */
export interface PowerStatus {
  keep_awake: "held" | "not_held" | "unsupported";
  running_turns: number;
  /** null: not known; don't ask. */
  on_battery: boolean | null;
}

/**
 * `reason_params.cause` of the A-local `undelivered` and `send_abandoned` (ui-contract.md § 2.5.2): why A's outbox
 * gave the request up. `send_abandoned` (state CANCELED; it notifies) is a Mode 3 request that may have reached B but
 * could not be confirmed, so it was canceled there. Optional and open: a value this build doesn't know, or none,
 * is worded as `waited`. The words of `send_abandoned` are composed by the app (`abandoned.ts`, `notices.rs`); those of `undelivered` with cause `rotated` too (`undeliveredRotatedWords`); the other `undelivered` words come from the back end (`explain_reason`).
 */
export type OutboxCause = "waited" | "refused" | "rotated";

/** The data a reason's words need (ui-contract.md § 2.5.1). */
export type ReasonParams = Record<string, string | number | null>;

/** Why an action isn't allowed (ui-contract.md § 2.5.8), the first row of its table that applies. */
export type WhyNot =
  | "peer_unpaired"
  | "peer_unverified"
  | "peer_key_unusable"
  | "grant_revoked"
  | "grant_expired"
  | "agent_not_shared"
  | "mode3_needs_own_device"
  | "mode_not_allowed"
  | "not_waiting"
  | "already_ended"
  | "not_ended"
  | "has_result"
  | "already_resubmitted"
  | "conversation_moved_on"
  | "not_resubmittable"
  | "max_attempts"
  | "wall_clock_used_up"
  | "spend_used_up"
  | "can_resubmit"
  | "no_conversation"
  | "b_may_resubmit"
  | "conversation_busy"
  | "runtime_may_continue"
  | "offline_with_files"
  | "no_results";

export interface ActionState {
  allowed: boolean;
  why_not: WhyNot | null;
}

export interface TaskActions {
  answer: ActionState;
  cancel: ActionState;
  resubmit: ActionState;
  send_again: ActionState;
  follow_up: ActionState;
  reveal_results: ActionState;
  /** A follow-up would start a fresh conversation on B (isolation flipped or B's copy changed since); Modes 1 and 2; a hint, false when unknown. */
  follow_up_starts_fresh?: boolean;
}

export interface SendTaskRequest {
  agent_key: string;
  skill_id: string | null;
  mode: number;
  caps: Caps;
  prompt: string;
  attachments: Attachment[];
  /** Local ID of an ended task this follows up, in its conversation (#174). */
  follow_up_of?: string | null;
  /**
   * The `since_ms` of this device's grant notice as shown (or `Date.now()` taken just before the notices were
   * fetched; never the time the window drew them). Once the task is queued, the grant notice (`grant_offers_more`)
   * of its device is dismissed if it hasn't changed since. Absent: nothing is dismissed.
   */
  notices_shown_ms?: number | null;
  /** The card this pass carries (C53). */
  card?: CardPass | null;
}

/** What a task is likely to cost, from earlier ones (batonly_client::estimate). */
export interface Estimate {
  /** Completed earlier tasks, not stopped by a cap. */
  samples: number;
  /** Of those, the ones with a cost. */
  spend_samples: number;
  /** Earlier tasks a cap stopped (not in the figures). */
  capped: number;
  spend_median_usd: string | null;
  spend_p90_usd: string | null;
  wall_clock_median_s: number;
  wall_clock_p90_s: number;
}

/** What B is asked to approve (the connector's `ApprovalKind`). */
export type ApprovalKind =
  /** A new task, before anything reaches the agent; `parts` is the message. */
  | "task_start"
  /** The other person's answer to the agent's question, in a task B approved; `context` is that question (none from an older connector). */
  | "answer"
  /** The same, in a task that started without B's approval: `context` is what was said in it so far, in order. */
  | "answer_unapproved_task"
  /** The agent asked in the middle of a task: `parts` is its request (empty if it said nothing), `context` the task so far. Each such wait has its own `view`. */
  | "agent_action";

/** What B is shown of a file's contents. */
export type FileContents =
  /** Text, all of it shown. */
  | "text"
  /** Text longer than can be shown: only its start. */
  | "text_truncated"
  /** Not text: nothing to show. */
  | "binary"
  /** Not loaded (yet; files in `context` never are). */
  | "loading"
  /** The download failed; tried again. The request is not ready meanwhile. */
  | "unavailable";

/** Who a part is from: the other person, B's agent (its question), or the runtime (what it asks to do). */
export type PartFrom = "requester" | "agent" | "runtime";

/** A part whose contents B can't see in full, and why (`ApprovalView.unseen`). */
export interface UnseenRef {
  /** Its index in `parts`, from 0. */
  part: number;
  reason: "truncated" | "binary" | "unavailable";
}

/** One run shown as a marker, as codes (ui-contract.md § Hidden-text markers). */
export interface CollapsedRun {
  kind: "blank_lines" | "spaces" | "tabs" | "marks";
  /** Lines, characters or marks, by kind. */
  count: number;
  /** The code points the run held: `U+XXXX`, each once. */
  code_points?: string[];
}

interface ApprovalPartCounts {
  /** Who it is from: always there. A part without it is not shown, and its request can't be approved. */
  from: PartFrom;
  /** Characters the part shows escaped. */
  hidden?: number;
  /** Kept joiners, selectors and soft hyphens. */
  unusual?: number;
  collapsed?: CollapsedRun[];
}

/** One part of a message as B is shown it. Everything in it is untrusted: shown as text only. */
export type ApprovalPart =
  | ({ type: "text"; text: string } & ApprovalPartCounts)
  | ({ type: "data"; json: string } & ApprovalPartCounts)
  | ({
      type: "file";
      name?: string | null;
      media_type?: string | null;
      total_bytes?: number | null;
      /** Bytes of the file shown in `text`. */
      shown_bytes: number;
      contents: FileContents;
      text?: string | null;
    } & ApprovalPartCounts);

/** An earlier message shown with an approval, part by part (its files by name and type only). */
export interface ContextMessage {
  /** Who wrote it: the other person, or B's agent (its question). */
  from: PartFrom;
  message_id: string;
  parts: ApprovalPart[];
}

/**
 * A task waiting for B's approval on this computer's connector (#16): the
 * connector's view (`PendingApproval`) and who asked.
 */
export interface ApprovalView {
  task_id: string;
  /** Untrusted text from the other device. */
  requester_name: string | null;
  requester_id: string;
  agent_id: string;
  skill_id: string | null;
  kind: ApprovalKind;
  /** The other side's ID of the message the approval covers. */
  message_id: string;
  /** The message the approval covers, part by part, file contents included. */
  parts: ApprovalPart[];
  /** The earlier messages shown with it, in order (an answer in a task that started without approval, the agent's own request); absent when none. */
  context?: ContextMessage[];
  /** RFC 3339: when this wait began. Each wait of a task has its own `view`. */
  wait_started?: string;
  /** How many invisible characters the parts show escaped. */
  hidden: number;
  /** Joiners, variation selectors and soft hyphens kept as they are. */
  unusual: number;
  /** More of them than ordinary text needs: they may carry hidden text. */
  many_unusual: boolean;
  /** Every run the connector shows as a marker, as codes. */
  collapsed: CollapsedRun[];
  /** Files attached to the message. */
  files: number;
  /** B is shown everything the approval covers. False: the connector refuses an approval (`files_not_shown`). */
  ready: boolean;
  /** The parts that can't be shown in full: with any, an approval must say so (`unseen_ack`). */
  unseen: UnseenRef[];
  /** Names exactly this view. An approval carries it; the connector refuses one whose view is no longer current. */
  view: string;
  /** RFC 3339: when the connector refuses it by itself. */
  deadline: string | null;
  /** #424: the extraction rule A's text matched (`ignore_instructions`, `reveal_instructions`, `ask_instructions`); absent when none. A flag, not a refusal: it only means what looks like a direct request for the skill or system instructions was seen, nothing about other attempts or what the agent does. */
  extraction_flag?: string;
  /** B pays for this task as one of the requester's free starter tasks: "You pay: free task `used` of `of`, up to $`cap_usd`". Absent for any other task. */
  starter?: { used: number; of: number; cap_usd: string };
  /** #846: how many of this requester's replies on this grant the reply check withheld in the last 24 hours. Absent (0) until B's reply check reports. */
  requester_withheld_24h?: number;
  /** #846: the reply check's repeat-hit pause is why this task asks B. Absent (false) otherwise. */
  reply_check_repeat?: boolean;
  /** Another device paired with this connector uses the same name. */
  name_shared?: boolean;
  /** C46: the name the agent's card gives the skill (its `name` in connector.toml, else its ID); absent when the agent does not list the skill, so a friend's text is never a card's name. The card one friend sees can leave out a skill this still names (one their grant refuses, or one the runtime does not load). */
  card_name?: string;
  /** C46: the kind of device the requester said it is when a link let it in (C49's record; invite.md's closed list); absent when not known. */
  requester_kind?: JoinerKind;
  /** C46: the name the owner typed for the requester ("Add name", C49); absent when none. Never the name the device sent (`requester_name` is that one). */
  requester_typed_name?: string;
}

/** C46: the kind of device a friend's side says it is (invite.md § The kind of device), a closed list. */
export type JoinerKind =
  | "iphone"
  | "ipad"
  | "android_phone"
  | "android_tablet"
  | "mac"
  | "windows"
  | "linux"
  | "chromebook"
  | "other";

/**
 * #846: what B's activity view says of the reply check for one task (B's own app only; never sent to
 * A). Every field is absent until B's reply check sets it, and the desktop shows nothing meanwhile
 * (`lib/replyCheck.ts`). `reply_withheld_class` is a code from the closed set `secret`, `verbatim`,
 * `squeezed`, `fingerprint`, `ledger`, `unavailable`, or `other` for one a later build adds.
 */
export interface ReplyCheckTask {
  /** The check withheld this task's reply (it ended `FAILED` `reply_withheld`). */
  reply_withheld?: boolean;
  /** Audit-only mode: the check would have withheld a reply and delivered it. */
  reply_would_withhold?: boolean;
  reply_withheld_class?: string;
}

/** What B decided, and for an approval, what it covers. */
export interface ApprovalDecision {
  approve: boolean;
  /** The `view` of the request as it was on screen. */
  view?: string;
  /** B said to approve although part of the request can't be shown. */
  unseenAck?: boolean;
  /** B's note to A on a decline (#407): trimmed, at most 500 characters; never sent with an approval. */
  note?: string;
}

/** B's approvals on this computer. */
export interface ApprovalsState {
  /** This computer has a connector. */
  available: boolean;
  /** It runs, so a decision takes effect now. */
  running: boolean;
  /** Why the list can't be read, if so. */
  problem: string | null;
  items: ApprovalView[];
}

/** `warnings`: the lines to list, and the clock state from the same answer (the clock line is not among them). */
export interface WarningsView {
  lines: string[];
  clock_off: boolean;
  /** C89: a code the window has words for (`app_key_store_canceled`, `app_key_store_identity_gone`); its raw line is not in `lines`. */
  failure?: string | null;
}

/** `relay_status`: the relay connection's state. The window does not call it; it gets `clock_off` through `warnings` (`WarningsView`). */
export interface RelayStatus {
  /** The relay refuses this computer's connection or what it sends because its clock is off (by more than 5 minutes when connecting, 15 for an envelope); sending pauses until it is set right. */
  clock_off: boolean;
}

export interface AppInfo {
  version: string;
  backend: string;
  /** null: results are not saved (results_note says why). */
  results_dir: string | null;
  /** One line about the results folder, if there is something to say. */
  results_note?: string | null;
  /** The update channel this build follows (#404); fixed at build time. */
  update_channel: "stable" | "beta";
}

// ---------- pairing (batonly_client::pairing) ----------

/** The relay a pasted pairing link names, before Pair is pressed. */
export interface LinkRelay {
  host: string;
  /** Before this computer's first pair: whether it's the relay it would use by default. */
  usual: boolean;
  /** This computer already uses a different relay, so Pair refuses the link. */
  refused: boolean;
}

export type PairStart = { how: "show"; name: string | null } | { how: "join"; link: string; name: string | null };

/** The other device, as the safety-code screen shows it. */
export interface PairPeer {
  device_id: string;
  /** Untrusted text from the other device. */
  name: string | null;
  relay_host: string;
  words: string[];
  /** How the words were made: shown as "Safety words · v2". */
  code_version?: number;
}

export type PairStage =
  | { stage: "connecting" }
  | { stage: "link"; link: string; app_link: string; expires_at: string }
  /** Show role: a device answered the link; its words aren't ready to compare yet. */
  | { stage: "peer_connecting"; device_id: string }
  | { stage: "confirm"; peer: PairPeer }
  | { stage: "waiting"; peer: PairPeer }
  | { stage: "paired"; device_id: string; name: string | null; other_joiners: number }
  | {
      stage: "failed";
      /** English, kept for now; word the failure from `code` and `params`. */
      message: string;
      /** Why: every failure has one. An unknown code is the generic failure. */
      code: PairFailCode;
      /** What `code` needs to be worded; only for the codes that have any. */
      params?: PairFailParams;
    };

/** Why a pairing session ended without a pair (ui-contract § 2.2). */
export type PairFailCode =
  /** With `PairUnsupportedVersion` params. */
  | "pair.unsupported_version"
  /** The other device's check did not pass. */
  | "pair.bad_commitment"
  /** The other device did not finish within 2 minutes. */
  | "pair.reveal_timeout"
  /** A second device answered the link (`leaked` is set too). */
  | "pair.link_leaked"
  /** This device answered that link before. */
  | "pair.link_used"
  /** This device already holds a pair with the other one (remove it first). */
  | "pair.already_paired"
  /** Cancelled on this device. */
  | "pair_cancelled"
  /** Nobody answered the link, or the other device stopped answering, in time. */
  | "pair_timeout"
  /** The relay couldn't be reached or the connection was lost; params `{relay_host}`. */
  | "relay_unreachable"
  | "link_expired_or_used"
  /** This device's user said the words don't match. */
  | "self_mismatch"
  /** The other device's user said the words don't match. */
  | "peer_mismatch"
  | "peer_gave_up"
  | "peer_cancelled"
  /** The other device's answer doesn't match its link. */
  | "answer_mismatch"
  /** Params `{role}`: for `show`, the other device may already list this one. */
  | "save_failed"
  /** Params `{limit_s}`. */
  | "session_limit"
  | "start_failed"
  | "identity_error"
  | "key_rotation_running"
  | "internal"
  | (string & {});

/**
 * `pair.unsupported_version`: the link was made for another pairing handshake than this app's.
 * `older: true`: the other device (which made the link) runs an older Batonly: ask its user to update, then to
 * send a new link. `older: false`: this app is the older one: update it, then open the link again.
 */
export interface PairUnsupportedVersion {
  older: boolean;
  /** The handshake version of the link (the other device's). */
  peer_version: number;
  /** The handshake version this app speaks. */
  ours: number;
}

/** The parameters of a failed pairing's `code` (one shape per code that has any). */
export type PairFailParams =
  | PairUnsupportedVersion
  /** `relay_unreachable` */
  | { relay_host: string }
  /** `save_failed` */
  | { role: "show" | "join" }
  /** `session_limit` */
  | { limit_s: number };

export type PairingView = PairStage & {
  /** Identifies the session, so a late click can't act on a newer one. */
  id: number;
  role: "show" | "join";
  /** More than one device answered the link. */
  leaked: boolean;
  /** A device whose words didn't match was turned away; still waiting. */
  declined_one: boolean;
};

// ---------- re-verification (batonly_client::model::ReverifyView) ----------

/** How a re-verification ended. `match` is only ever this device's own user's answer (`by_peer: false`). */
export type ReverifyOutcome =
  | "match"
  | "mismatch"
  | "declined"
  | "cancelled"
  | "timeout"
  | "bad_commitment"
  | "incomplete"
  | "busy"
  | "rate_limited"
  | "stale_key"
  /** The other device needs to update Batonly. */
  | "unsupported"
  /** The other device sent `match` before this one showed its words: ended, nothing changed. */
  | "out_of_order"
  /** A result from the other device this app doesn't know. */
  | "other";

export type ReverifyStage =
  /** Initiator: asked; the other user must accept on their device. */
  | { stage: "waiting_for_peer" }
  /** Responder: "Is <name>'s user with you to compare safety words now?" Nothing is sent before an answer. */
  | { stage: "prompt" }
  /** Responder: accepted; waiting for the other device. */
  | { stage: "waiting_for_reveal" }
  /** Compare the words (labelled "Safety words · v2"), then Match or Doesn't match. */
  | { stage: "compare"; words: string[]; code_version: number }
  | {
      stage: "done";
      outcome: ReverifyOutcome;
      /** The other device ended it, not this one. */
      by_peer: boolean;
      /** The copy to show (English). */
      message: string;
      /** This computer's record of the pair is now flagged unverified. */
      flagged: boolean;
    };

/** A re-verification with one paired device (running, or the last one). */
export type ReverifyView = ReverifyStage & {
  device_id: string;
  /** Untrusted text from the other device. */
  name: string | null;
  /** Pass it back to `reverifyRespond` / `reverifyDecide`, so an answer goes to the request that was shown. */
  session: string;
  side: "initiator" | "responder";
  /**
   * RFC 3339 (UTC): when the current step ends by itself unless it moves on first, by the clock the backend
   * enforces. `waiting_for_peer`, `prompt`: 15 minutes from the request. `waiting_for_reveal`: 2 minutes from
   * the relay taking this device's nonce (15 minutes from Accept until it has). `compare`: 15 minutes from
   * when the words appeared. Absent once `done`. It changes within a stage: take it from each update.
   */
  expires_at?: string;
  /** The other device reported that its check failed; a warning, never a change to this computer's record. */
  peer_warning?: string;
};

/** A newer version of the app (src-tauri/src/updates.rs). */
export interface UpdateAvailable {
  version: string;
  current: string;
}

/**
 * What the updater has seen and noticed this run (`update_status`, ui-contract § 2.12.7; src-tauri/src/updates.rs).
 * Fetch again on `status-updated`. `notices` are `update_key_changed` and `update_record_damaged` (key IDs in the
 * params are for the log, never shown); `refused` is the last check's refusal, if it was one.
 */
export interface UpdateStatus {
  up_to_date: boolean;
  /** Signing time of the newest release this computer has seen on the build's channel, unix seconds. */
  newest_signed_at: number | null;
  notices: IpcError[];
  refused: IpcError | string | null;
  /** When `refused` was found, unix seconds: it stays until a verified check clears it. */
  refused_at?: number | null;
}

// ---------- background (src-tauri/src/background.rs) ----------

/** What a notification click or a tray menu line asked the window to open. */
/** `sharing_settings`: Settings, at Sharing; only from the sharing icon's launch argument (#1316). */
/** `hand`: "In your hand" (C46), from the notice for several waiting cards (#1450). */
export type OpenTarget =
  | { kind: "task"; local_id: string }
  | { kind: "approvals" }
  | { kind: "hand" }
  | { kind: "inbox" }
  | { kind: "sharing_settings" }
  /** Item 895: "Is everything ready?" (`ShareAgain` at its check); only from the `sharing` window's "Show these settings". */
  | { kind: "share_check" }
  /** The box setup screen, for finishing a legacy setup record; only from the `sharing` window's "Continue". */
  | { kind: "box_setup" };

/** Something about the tray for the window to say (or, with `ready`, to stop saying). */
export interface BackgroundNote {
  /**
   * `checking`: closing was held back while the desktop is asked about its tray. `none`: the answer was no.
   * `lost`: the tray went away and the hidden window came back; `gone`: it went away with the window on screen.
   * `ready`: the tray is there.
   */
  kind: "checking" | "none" | "lost" | "gone" | "ready";
  /** Where the tray icon lives (`BackgroundSettings.place`); `placeWords` has the words. */
  place: string;
}

/** Whether closing the window keeps Batonly running. */
export interface BackgroundSettings {
  /** The setting. */
  keep_running: boolean;
  /** This desktop has a tray icon to come back from; without one, closing the window quits. */
  available: boolean;
  /** Where the icon lives, as a code: `menu_bar`, `notification_area` or `system_tray` (lib/background.ts `placeWords`). */
  place: string;
  /** The number of the newest change the Rust side applied; the next change is numbered above it. */
  seq: number;
  /** `checking`: the desktop is being asked whether it shows the icon (Linux, for a few seconds). */
  tray: "ready" | "checking" | "none";
  /** In the reply to a change: it was dropped, a newer one had already been applied. */
  superseded?: boolean;
}

/** First run (D4, src-tauri/src/terms.rs): the beta terms version to ask about, and whether it was accepted here. */
export interface TermsStatus {
  version: string;
  accepted: boolean;
}

/** A problem from the Rust side: a code and its parameters; the words are written here (lib/billing.ts). */
export interface IpcError {
  code: string;
  params: Record<string, unknown>;
}

/**
 * A's own ceiling on every Mode 2 key it mints (src-tauri/src/key_limits.rs): its highest spend limit and
 * longest life, which no grant can raise. A Mode 2 or 3 send above `spend_usd` is refused: `send_task` rejects
 * with `{code: "spend_over_ceiling", params: SpendOverCeilingParams}`.
 * `spend_usd` bounds each key's limit and what one attempt of a task spends over all its keys (renewals
 * included); a resubmission gets what the earlier attempts left of it.
 * A task runs at most `lifetime_s` × 6 (its key and 5 renewals).
 */
export interface KeyLimits {
  /**
   * Always present. True: the stored ceiling couldn't be read, the fields are the defaults, and every send A pays
   * for is refused (`ceiling_unreadable`) until `set_key_limits` writes it again.
   */
  stored_unreadable: boolean;
  /** Decimal string, USD. */
  spend_usd: string;
  /** Seconds. */
  lifetime_s: number;
  min_spend_usd: string;
  /** The highest `spend_usd` that may be set (`"1000.00"`). */
  max_spend_usd: string;
  min_lifetime_s: number;
  max_lifetime_s: number;
  default_spend_usd: string;
  default_lifetime_s: number;
}

/**
 * What `set_key_limits` answers: the ceiling as set, and how many running tasks will stop because the new ceiling
 * leaves them no key that can still spend (a task whose key only gets a lower limit goes on, and is not counted).
 * New tasks use the new ceiling.
 * `preview_key_limits` answers the same shape for a change it does not make: the ceiling it would store and the
 * tasks that would stop, counted when asked.
 */
export interface KeyLimitsSet extends KeyLimits {
  tasks_stopping: number;
}

/** A's setting "Use my key automatically when free tasks run out" (12q A3), when it is on. Null from `autoPay()`: off. */
export interface AutoPay {
  /** The most one task it sends may spend, a decimal string, USD. */
  spend: string;
  /** The most it may commit to in a rolling 24 h; null: three times `spend`. */
  daily: string | null;
  /** When it was turned on, ms. A refusal from before is never paid for. */
  since_ms: number;
}

/**
 * A change to `KeyLimits`; a field left out (or null) stays as it is. A field of the wrong kind (a lifetime that
 * isn't a whole number of seconds, a spend that isn't a decimal string) is refused as `bad_amount {field}`.
 */
export interface KeyLimitsChange {
  spend_usd?: string | null;
  lifetime_s?: number | null;
}

/** What a re-issued grant offers beyond what A last saw, for one agent (`GrantNotice.changes`). */
export interface GrantChange {
  agent_id: string;
  change: "mode2_added" | "mode3_added" | "cap_raised" | "cap_lifted";
  /** For a cap. */
  field?: "spend_usd" | "wall_clock_s" | "turns";
  /** For a cap: the maximum A last saw (a decimal string for `spend_usd`, an integer otherwise). */
  from?: string | number;
  /** For a cap: the new maximum; absent when lifted. */
  to?: string | number;
}

/**
 * The `params` of `send_task`'s `spend_over_ceiling`: the task's spend cap (`value`) is above A's own ceiling per
 * key (`limit`, `KeyLimits.spend_usd`). Both are decimal strings, USD.
 */
export interface SpendOverCeilingParams {
  field: "caps.spend_usd";
  value: string;
  limit: string;
}

/**
 * A device whose re-issued grant offers more (`grant_notices`): shown until `dismiss_grant_notice` (with
 * `shownMs`, only when that is at or after `since_ms`), or a send to that device with `notices_shown_ms` at or
 * after `since_ms`. Pass the `since_ms` shown back as `shownMs` / `notices_shown_ms`; every change makes
 * `since_ms` strictly later. `peer_name` is untrusted (B's).
 */
export interface GrantNotice {
  device_id: string;
  peer_name: string | null;
  changes: GrantChange[];
  /** When it last changed, ms since the epoch. */
  since_ms: number;
}

/**
 * `set_key_limits` and `preview_key_limits` rejections (family `key_limits`): `bad_amount {field}`,
 * `spend_ceiling_too_low {field, min_usd}`, `spend_ceiling_too_high {field, max_usd}`,
 * `lifetime_out_of_range {field, min_s, max_s}`, `store_failed`, `internal`.
 */
export type KeyLimitsErrorCode =
  | "bad_amount"
  | "spend_ceiling_too_low"
  | "spend_ceiling_too_high"
  | "lifetime_out_of_range"
  | "store_failed"
  | "internal";

/** What the app may know about the OpenRouter management key: never the key (src-tauri/src/billing.rs). */
export interface BillingStatus {
  /** Whether sending a task A pays for needs the key (not with simulated peers). */
  needed: boolean;
  state: "not_set" | "set" | "unusable";
  /** The key's last four characters, when set. */
  last4: string | null;
  /** Why it is unusable. */
  problem: IpcError | null;
  /** Windows: the folder the key is kept in, when other users of the computer may be able to read it. */
  exposed_dir: string | null;
}

/** What A decided after a save was first refused. */
export interface SaveChoices {
  /** Save although OpenRouter couldn't be asked about the key. */
  unchecked?: boolean;
}

/** A saved key: the new status, and what OpenRouter said (null when saved unchecked). */
export interface Saved {
  status: BillingStatus;
  check: KeyCheck | null;
}

/**
 * Whether the management key's OpenRouter workspace carries a budget (`KeyCheck.workspace_budget`):
 * - `set`: it has one; `limit_usd` (decimal string) and `reset` (`"daily"`, `"weekly"`, `"monthly"`; absent: it
 *   does not reset) are there when OpenRouter gave them.
 * - `none`: OpenRouter listed the budgets that apply and none is the workspace's. The usual case, not an error.
 * - `not_available`: the plan or the API doesn't offer budgets for this key.
 * - `unknown`: it couldn't be read.
 */
export type WorkspaceBudget =
  | { state: "set"; limit_usd?: string; reset?: string }
  | { state: "none" }
  | { state: "not_available" }
  | { state: "unknown" };

/** What OpenRouter says about a management key that works. Amounts are decimal strings. */
export interface KeyCheck {
  limit_usd: string | null;
  limit_remaining_usd: string | null;
  expires_at: string | null;
  /** OpenRouter accepted the key but didn't say whether it is a management key. */
  kind_unknown: boolean;
  /**
   * What firmly limits what A can be charged (a task key's own limit does not): the workspace budget, or the
   * balance with auto top-up off. Always present.
   */
  workspace_budget: WorkspaceBudget;
  /** The account's credit left, USD; null when it couldn't be read. */
  balance_usd: string | null;
  /** Whether the account buys more credit by itself: `"unknown"` when OpenRouter doesn't say (today: always). */
  auto_topup: boolean | "unknown";
}

/** What "Erase my data on the server" would remove or end (`relay_erase_preview`, src-tauri/src/relay_erase.rs). */
export interface RelayErasePreview {
  pairs: number;
  open_tasks: number;
  queued_messages: number;
  /** The hosts of the relays that would be purged: text from outside, shown only through `quotedFile`. */
  relays: string[];
  /** No connected device names a relay: the one listed is the app's default. */
  relay_assumed: boolean;
  /** Identifies the preview; `relay_erase` takes only this, and refuses (`preview_changed`) if it no longer holds. */
  plan_id: string;
}

/** What an erase did (`relay_erase`). */
export interface RelayEraseResult {
  pairs_removed: number;
  tasks_ended: number;
  peers_told: number;
  /** Some model keys could not be switched off yet. */
  keys_pending: boolean;
  relays_erased: string[];
}

/** Where this computer's own device key rotation is (ui-contract.md § 2.9.3; `OwnRotationView::step`). */
export type RotationStep = "register" | "allow" | "queue" | "held" | "waiting" | "ready" | "done";

/** One paired device in the rotation (`OwnRotationPeer`). `name` comes from the other device: show it only quoted. */
export interface RotationPeer {
  device_id: string;
  name: string | null;
  status: "to_allow" | "to_queue" | "held" | "waiting_for_relay" | "accepted" | "excluded" | "unpaired";
  /** For `held`: why its pairing record can't be used. */
  pin?: "unreadable" | "mismatched" | "missing";
  /** The relay didn't take the message to it yet. Unknown: neither a failure nor proof the device took the key. */
  old_id_refused_unknown: boolean;
  /** After `done`: the device took the new key (not that its user re-checked it). */
  applied: boolean;
  /** After `done`: the device's user re-checked the new key. */
  rechecked: boolean;
  /** The message's lifetime ended before the relay took it: only stopping to wait ends the wait. */
  expired: boolean;
  /** It may still trust the old key: tell the user to remove this computer there. */
  still_trusts_old_key: boolean;
  /** Present when the user can stop waiting for it now. */
  stop_waiting?: "cuts_off";
}

/** `OwnRotationView`: this computer's own key change, under way or finished and still followed. */
export interface Rotation {
  old_device_id: string;
  new_device_id: string;
  at: string;
  step: RotationStep;
  peers: RotationPeer[];
  /** Nothing was sent yet: it can still be thrown away. */
  discardable: boolean;
  reconnect: boolean;
  /** The relay the rotation runs on (never taken from here). */
  relay: string;
}

/** `OldKeyNotice`: a paired device that may still trust this computer's old key. `name` is the other side's word. */
export interface OldKeyNotice {
  device_id: string;
  name: string | null;
  why: "excluded" | "unpaired" | "not_accepted" | string;
  at: string;
  /** The user dismissed it. The record is kept; the page counts it and shows it on request. */
  dismissed: boolean;
}

/** What `rotation_start` answers: the rotation, and whether it is an earlier unfinished one brought back. */
export interface RotationStarted {
  rotation: Rotation;
  continued: boolean;
}

/** `rotation_status` (src-tauri/src/own_rotation.rs). */
export interface RotationState {
  rotation: Rotation | null;
  notices: OldKeyNotice[];
}

/** What "Send feedback" would send: the exact body, and where it goes (`feedback.rs`). */
export interface FeedbackPreview {
  body: string;
  destination: "github_issue";
  /** SHA-256 of `body`: `feedback_send` opens only the report previewed with it. */
  token: string;
}
