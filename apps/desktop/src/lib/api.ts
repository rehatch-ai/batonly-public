// The only place the UI talks to the Rust side. Every call is a command
// registered in src-tauri/src/lib.rs; task changes arrive as events.

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { VersionProblem } from "./versionWords";
import type {
  AgentNotice,
  AgentSummary,
  AppInfo,
  AutoPay,
  ApprovalsState,
  Attachment,
  BackgroundNote,
  BackgroundSettings,
  BillingStatus,
  Caps,
  Estimate,
  GrantNotice,
  InviteJoinView,
  KeyCheck,
  KeyLimits,
  PowerStatus,
  KeyLimitsChange,
  KeyLimitsSet,
  FeedbackPreview,
  RelayErasePreview,
  RelayEraseResult,
  SaveChoices,
  Saved,
  LinkRelay,
  OpenTarget,
  PairingView,
  PairStart,
  PeerView,
  ReasonParams,
  RelayStatus,
  Removal,
  Rotation,
  RotationStarted,
  RotationState,
  WarningsView,
  RestoredFiles,
  ReverifyView,
  SendTaskRequest,
  TaskView,
  UpdateAvailable,
  UpdateStatus,
  TermsStatus,
} from "./types";
import { RELAY_ERASE_PHASE_EVENT } from "./relayErase";
import type { Program, Programs, TurnedOn } from "./shareStart";
import type { FriendsPage } from "./friendsNotice";
import type { BoxSetupRecord, BoxSetupView } from "./boxSetup";

export const TASK_EVENT = "task-updated";
export const AGENTS_EVENT = "agents-updated";
export const STATUS_EVENT = "status-updated";
export const PAIRING_EVENT = "pairing-updated";
export const PEERS_EVENT = "peers-updated";
export const REVERIFY_EVENT = "reverify-updated";
export const UPDATE_EVENT = "update-available";
/** `sharing_window::KEY_STEP_EVENT` (C47 part C). */
export const SHARING_KEY_STEP_EVENT = "sharing-key-step";
export const PAIR_LINK_EVENT = "pair-link";
/** The link opened is the one this app made for someone else (G9). */
export const OWN_LINK_EVENT = "pair-own-link";
export const APPROVALS_EVENT = "approvals-updated";
/** B's connector status changed (#387 PR F3a); the payload is `status.get`'s result. Listened to by the screens of a later PR. */
export const CONNECTOR_STATUS_EVENT = "connector-status-updated";
/**
 * B's connector notices (#387 PR F3b): `task.changed`, `peer.changed` and `grant.changed` each tell the window to read
 * the list again (`connectorActivity`, `connectorPeers`, `connectorGrants`); the payload is only the event's `seq`.
 */
export const CONNECTOR_ACTIVITY_EVENT = "connector-activity-updated";
export const CONNECTOR_PEERS_EVENT = "connector-peers-updated";
/** C100: the owner said yes to a removal's system question (`{peer}`); it can take a minute or two. */
export const UNPAIR_STARTED_EVENT = "connector-unpair-started";
export const CONNECTOR_GRANTS_EVENT = "connector-grants-updated";
/** C49: the owner's notices changed (`notices.changed`): read `connectorNotices` again. */
export const CONNECTOR_NOTICES_EVENT = "connector-notices-updated";
/** C49 part 4b: a six-word check changed (`reverify.changed`): read `connectorReverifyView` again. */
export const CONNECTOR_REVERIFY_EVENT = "connector-reverify-updated";
/** C49 part 4b: one six-word check as `reverify.view` gives it (ui-contract.md § reverify.view). */
export type ConnectorReverifyCheck = {
  session: string;
  side: "initiator" | "responder";
  stage: "waiting_for_peer" | "prompt" | "waiting_for_reveal" | "compare" | "done";
  words?: string[];
  outcome?: string;
  by_peer?: boolean;
  flagged?: boolean;
  expires_at?: string;
  words_shown: boolean;
  peer_warned: boolean;
  at: string;
};
export type ConnectorReverifyView = { peer: string; check: ConnectorReverifyCheck | null };
/** The payload of the three notices above. */
export type ConnectorNotice = { seq: number };
/** One changed field of a `grant.preview` (ui-contract.md § 5.5); `from`/`to` are the field's JSON values, `null` for none. */
export type GrantPreviewChange = {
  field: string;
  agent_id?: string;
  skill_id?: string;
  from: unknown;
  to: unknown;
};
/** A coded finding; the window words it. */
export type GrantPreviewWarning = { code: string; params: Record<string, unknown> };
/**
 * `grant.preview`'s result as the connector gives it (#387 PR G2; ui-contract.md § 5.5): what issuing the spec would
 * change. `base_grant_id` and `base_revision` are absent for a new grant; the issue sends them back.
 */
export type GrantPreview = {
  seq: number;
  base_grant_id?: string;
  base_revision?: number;
  changes: GrantPreviewChange[];
  widens: boolean;
  restarts_runtime: boolean;
  affected_requesters: string[];
  running_tasks: number;
  payer_switch?: { agent_id: string; from: string; to: string }[];
  starter_exposure?: { per_person_usd: string; daily_budget_usd: string };
  warnings: GrantPreviewWarning[];
};
/**
 * `grant.issue`'s result as the connector gives it (ui-contract.md § 5.5): the signed grant (`Grant::to_value`), the
 * issue's coded findings, and what starter tasks can cost B.
 */
/** What `share_own_devices` keeps (G21): who confirmed what, when, with which versions. */
export type OwnDevicesRecord = {
  providers: string[];
  confirmed_at: number;
  agent_version: string | null;
  app_version: string;
};
/** What `vitals_status` gives (G22b): whether the person was asked, whether it is on, and what was sent, exactly. */
export type VitalsBody = {
  /** The event as the collector writes it: `app_opened`, `setup_step_reached:3`, `crash:panic`. */
  event: string;
  install_id: string;
  app_version: string;
  os: string;
  ts: number;
};
/** One event handed to the network, and what came back. */
export type VitalsSent = { body: VitalsBody; outcome: "tried" | "accepted" | "refused" | "no_answer" };
export type VitalsStatus = { asked: boolean; enabled: boolean; sent: VitalsSent[] };
/** The events the window may report itself (the rest are sent by the app). */
export type VitalsNote =
  | { event: "setup_step_reached"; step: number }
  | { event: "setup_completed" }
  | { event: "setup_failed"; code: string }
  | { event: "pair_completed" };
export type GrantIssued = {
  grant: Record<string, unknown>;
  warnings?: GrantPreviewWarning[];
  starter_exposure?: { per_person_usd: string; daily_budget_usd: string };
};
/**
 * "Approve and stop asking"'s result (#407 part 2; ui-contract.md § 5.10): `grant.issue`'s answer, then the task's new
 * state, or, when the approval was refused after the grant changed, its `{code, params}` (the task still waits).
 */
export type ApprovedAndAllowed = {
  grant: GrantIssued;
  task_state?: string;
  approval_error?: { code: string; params: Record<string, unknown> };
};
/**
 * `config.update`'s and `config.undo`'s result (#387 PR H2; ui-contract.md § 5.5): the backup of the change (`null` when
 * nothing changed), whether the connector must restart for it, and the keys that applied at once (none today).
 * `backup_listed: false` (otherwise absent): the change is written, but its backup is listed (and can be undone) only
 * after the connector's next start.
 */
export type ConfigWritten = {
  backup_id: string | null;
  backup_listed?: false;
  restart_needed: boolean;
  live: string[];
};
/**
 * B's connector as a service (#387 G3; ui-contract.md § 5.7, § 5.10). Sent with the fresh `ConnectorState` whenever it
 * changed: when the control socket goes up or down, after a service command, and while the socket is down, at a look
 * that starts at 2 s and doubles to 30 s while nothing changes.
 */
export const CONNECTOR_STATE_EVENT = "connector-state-updated";
/** A code and its named values; the window words it. */
export type Coded = { code: string; params: Record<string, unknown> };
/** Why an installed unit would not be started: offer install again. `unsafe`'s `problem` is the library's word. */
export type UnitProblem = { kind: "changed" } | { kind: "unsafe"; problem: string };
/** `service::setup_state` (§ 5.7 step 2) as the library gives it. */
export type ConnectorSetupState =
  | { state: "not_set_up" }
  | { state: "no_service" }
  | { state: "not_installed"; reason: "absent" | "foreign" | "other_data_dir" }
  | { state: "installed"; running: boolean; unit_problem: UnitProblem | null };
/**
 * Where B's connector stands (§ 5.7): step 2's state when the socket was not tried, else step 3's. `installed_stopped`
 * is the window's "stopped" (`last_exit`: the service manager's last exit status); `running` is a successful `hello`
 * (`restart_needed`: restart it to finish an update); `unreachable` carries the code found; `refused` is the lookup's or
 * the service manager's code. `setup` is step 2's answer when it was asked (a connector run by hand is `running` with a
 * `setup` of `not_installed` or `no_service`); `notes` are the lookup's skipped steps and the app's own (`stopped_for_update`; `copies_waiting_for_openclaw`: the service runs, but its copies for friends wait for OpenClaw, C94).
 */
export type ConnectorState = (
  | { state: "not_set_up" }
  | { state: "no_service" }
  | { state: "not_installed"; reason: "absent" | "foreign" | "other_data_dir" }
  | { state: "installed_stopped"; unit_problem: UnitProblem | null; last_exit: string | null }
  | { state: "running"; restart_needed: boolean; unit_problem: UnitProblem | null; paused?: string | null }
  | { state: "unreachable"; code: string; params: Record<string, unknown> }
  | { state: "connect_failed" }
  | { state: "needs_restart" }
  | { state: "starting" }
  | { state: "refused"; code: string; params: Record<string, unknown> }
) & {
  setup: ConnectorSetupState | null;
  source: "override" | "installed_unit" | "default" | "legacy" | null;
  notes: Coded[];
};
/** What a service command did. */
export type ShareVerdict =
  | "reviewed"
  | "unchecked_allowed"
  | "not_supported"
  | "unknown"
  | "not_allowed_anyone"
  | "not_allowed_other_account"
  | "not_allowed_cannot_tell"
  | "not_allowed_unfinished"
  | "not_checked";
/** #1351: why an OpenClaw found on a Mac can't be used. */
export type OpenclawProblem = "program_not_found" | "node_not_found";
export type ShareDetected = {
  openclaw: {
    config: "missing" | "found" | "unreadable";
    program: boolean;
    version: string | null;
    verdict: ShareVerdict;
    /** #1351 (macOS): why the OpenClaw found can't be used, when the verdict does not say it. */
    problem?: OpenclawProblem;
    /** A0b (#68): why its version is not supported yet. */
    version_problem?: VersionProblem;
  } | null;
  hermes: { version: string | null; verdict: ShareVerdict; version_problem?: VersionProblem } | null;
  /** #1342: every Hermes the search looked at, in order (its folder: this screen only). */
  hermes_found?: { folder: string; version: string | null; verdict: ShareVerdict; version_problem?: VersionProblem }[];
  /** #1490: the sharing folder is set up already (`sharing_turn_on` then makes no setup). */
  set_up?: boolean;
};
/** What the main window may ask the `sharing` window to show (`sharing_window::SHOWS`): the AI key box's forms (C16 part 2), the six-word switch (C15), the offer screen (C44) and "Share your agent" (`turn_on`, C44 part 3b). */
/** `turn_on_ask` (C108): "Share your agent" with Rust's question already asked, for a "Turn sharing on" press. */
export type SharingShows = "key" | "ai_key_add" | "ai_key_change" | "ai_key_copy" | "offer" | "six_words" | "turn_on" | "turn_on_ask";
/** `sharing_view`'s answer: the view (C15; `offer`, C44) and the key box's form, runtime and card limit (C16 part 2). */
export type SharingView = {
  view: "key" | "offer" | "six_words" | "turn_on";
  form: "save" | "change" | "copy";
  runtime: "openclaw" | "hermes" | null;
  cardLimitUsd: string;
  /**
   * C108: true only on the first read after a `turn_on_ask` open (Rust mints and clears it): "Share your agent" presses
   * its own button once by itself, so Rust's question is up with no second press.
   */
  askNow?: boolean;
  /**
   * C108 (Randy): true once after an open that found this window open and only brought it to the front (Rust mints and
   * clears it). "Share your agent" then drops a failure it still shows; a plain focus never sets it.
   */
  fronted?: boolean;
};
/** C16 part 2: `ai_key_status`'s answer. */
/** `keptAfter`: sharing could not start again after the last "Remove key" or change, and that run still runs. */
export type AiKeyStatus = {
  saved: boolean;
  runtime: "openclaw" | "hermes" | null;
  keptAfter?: "removed" | "changed" | null;
};
/** #1342: where a Hermes choice comes from: never a path. */
export type HermesFrom = { from: "found"; index: number } | { from: "window" };
/** A chosen Hermes program, checked. */
export type HermesChecked = { folder: string; version: string | null; verdict: ShareVerdict };
/** What a change of the saved program did: `saved` null when nothing was saved. */
export type HermesSetResult = {
  checked: HermesChecked;
  saved: null | "restarted" | "next_start" | "not_restarted";
  cancelled?: boolean;
};
/** Whether this is a Hermes setup, and its saved program now (`program` null: none saved). */
export type SavedHermesState = { hermes: boolean; program: SavedHermes | null };
/** #1351: the saved OpenClaw setup on a Mac, as a start would find it now (codes only). */
export type SavedOpenclawState = { openclaw: boolean; problem: string | null; refused: boolean };
/** The Hermes program a start uses, now (#1342): the one chosen (`chosen`), else the one the sharing part finds. */
export type SavedHermes = {
  folder: string;
  chosen: boolean;
  gone: boolean;
  verdict: ShareVerdict;
  warning: null | "group" | "cannot_tell" | "unfinished";
  refused_from: string;
};
export type ShareCheck = {
  ok: boolean;
  checks: { check: string; status: "pass" | "warn" | "fail" | "skip"; code?: string; params?: Record<string, string> }[];
};

export type ConnectorServiceAction = {
  action: "installed" | "started" | "already_running" | "restarted" | "stopped" | "already_stopped" | "disabled";
};
export const OPEN_EVENT = "open-target";
export const NOTE_EVENT = "background-note";

/** What `web_search_state` gives (C63): whether a key is kept, until when the month's searches are used up, whether
 * Tavily no longer accepts the key. Never the key. */
export type WebSearchState = { key: boolean; usedUpUntil: string | null; keyRefused: boolean };

/** One part of a card's sentence (card.md): fixed words, or a gap with its hint and the word it starts with. */
export type SentencePart = { text: string } | { gap: string; word?: string };

/** A card as the owner sees it (C45): its name as a friend's list shows it, its sentence, and its file switch. */
export type OfferCard = {
  name: string;
  sentence: SentencePart[];
  /** The sentence is still the one Batonly drafted. */
  drafted: boolean;
  /** "Friends can add a file". */
  files: boolean;
};

/** One skill on "What should your agent offer?" (C44, `offer.rs`): the owner's own name and line, as text only. */
export type OfferSkill = {
  /** The skill's ID: what the switches name. */
  name: string;
  /** The name a person reads (Dee, 16 Dec 2026: "Loan calculator"); the ID when absent. */
  title?: string;
  line: string | null;
  offer: "offerable" | "needs_tools" | "refused";
  on: boolean;
  changed: boolean;
  waiting: boolean;
  /** Only for an offerable skill switched on (C45). */
  card?: OfferCard | null;
};

/** What `offer_view` and `offer_switch` give (C44): only the app's own facts and the owner's own skills. */
/**
 * What a press of "Copy invite link" needs to know (C44 part 2, `offer_invite_facts`). `holder`: who has access, by the
 * name the owner typed or the device's kind from its closed list (never the device's own name), or null. `sharing`:
 * `on`, `starting`, `off` (the owner turned it off) or `not_working`.
 */
export type InviteFacts = {
  runtime: "openclaw" | "hermes" | null;
  windows: boolean;
  keySaved: boolean;
  /**
   * C85: the shared OpenClaw agent is paid with the owner's own API key, found for certain (read-only). False (or
   * missing) for Hermes, a personal subscription and anything not found for certain.
   */
  ownApiKey?: boolean;
  someoneHasAccess: boolean;
  holder: { typedName: string | null; kind: string | null } | null;
  sharing: "on" | "starting" | "off" | "not_working" | "paused";
};
export type OfferView = {
  runtime: "openclaw" | "hermes";
  skills: OfferSkill[];
  somethingElse: boolean;
  askEachTask: boolean;
  name: string | null;
  nameFrom: "chosen" | "computer" | "none";
  keySaved: boolean;
  toolProfileRemoved: boolean;
  subscriptions: string[];
};

/** The name friends see, after "Your name" saved it (`offer_name_set`). */
export type OfferName = { name: string | null; nameFrom: "chosen" | "computer" };

/** One switch on the screen (`offer_switch`). */
export type OfferSwitch =
  | { what: "skill"; skill: string; on: boolean }
  | { what: "something_else"; on: boolean }
  | { what: "ask_each_task"; on: boolean }
  | { what: "card_files"; skill: string; on: boolean };

export const api = {
  /**
   * Record that this person ticked the box for `version` (a time is stored with it, on this computer only), then the
   * app restarts to start. Rejects with an `IpcError`: `terms_version_mismatch`, `terms_not_saved`.
   */
  acceptTerms: (version: string) => invoke<void>("accept_terms", { version }),
  /** Notices about agents not yet dismissed (e.g. `agent_became_shared`), oldest first; fetch again on `agents-updated`. */
  agentNotices: () => invoke<AgentNotice[]>("list_agent_notices"),
  agents: () => invoke<AgentSummary[]>("list_agents"),
  /** C16 part 2: "Remove key", after the app's own question: the key file goes and sharing, if on, starts again. */
  /** `restarted: false` (and `restartCode`): sharing is on and could not start again, so the running connector keeps the removed key until it stops. */
  aiKeyRemove: () => invoke<{ removed: true; restarted?: false; restartCode?: string }>("ai_key_remove"),
  /** C16 part 2: Settings' row: whether an AI key is saved (never the key) and the runtime shared. */
  aiKeyStatus: () => invoke<AiKeyStatus>("ai_key_status"),
  answer: (localId: string, text: string) => invoke<TaskView>("answer_task", { localId, text }),
  appInfo: () => invoke<AppInfo>("app_info"),
  /** B's side, when this computer runs the connector (#16). */
  approvals: () => invoke<ApprovalsState>("approvals_list"),
  /** The setting "Use my key automatically when free tasks run out"; null when it is off (the default). */
  autoPay: () => invoke<AutoPay | null>("auto_pay"),
  /** Whether closing the window keeps Batonly running (saved by the Rust side, in the data directory). */
  backgroundSettings: () => invoke<BackgroundSettings>("background_settings"),
  /** OpenRouter's management keys page, in the system browser. */
  billingOpenKeysPage: () => invoke<void>("ai_billing_open_keys_page"),
  /** OpenRouter's settings page for the account's balance and auto top-up, in the system browser. */
  billingOpenSettingsPage: () => invoke<void>("ai_billing_open_settings_page"),
  billingRemove: () => invoke<BillingStatus>("ai_billing_remove"),
  /**
   * Check the key with OpenRouter and, if it passes, store it. Rejects with an `IpcError` (a code and
   * parameters) and leaves the stored key as it was; `choices` is A's answer to an earlier refusal.
   */
  billingSave: (key: string, choices: SaveChoices = {}) => invoke<Saved>("ai_billing_save", { key, choices }),
  /** Settings → AI billing: whether the OpenRouter management key is set. The key itself never comes back. */
  billingStatus: () => invoke<BillingStatus>("ai_billing_status"),
  /** Ask OpenRouter about the typed key, or the stored one (null). Rejects with an `IpcError`. */
  billingTest: (key: string | null) => invoke<KeyCheck>("ai_billing_test", { key }),
  /** Phase 3 setup once: tick or clear the one box accepting the approved sharing-step words. */
  boxSetupAccept: (accepted: boolean, wordsVersion: number) =>
    invoke<BoxSetupView>("box_setup_accept", { accepted, wordsVersion }),
  /** Phase 3 setup once: finish setup and save the completion record (only switched-on skills are copied). */
  boxSetupContinue: () => invoke<BoxSetupView>("box_setup_continue"),
  /** Phase 3 setup once: the saved completion summary only (no finder, skills or sign-in calls). */
  boxSetupRecord: () => invoke<BoxSetupRecord>("box_setup_record"),
  /** Phase 3 setup once: start the one-time sign-in through the sharing folder/box interface. */
  boxSetupSignIn: () => invoke<BoxSetupView>("box_setup_sign_in"),
  /** Phase 3 setup once: switch one of the agent's skills on or off (all start off). */
  boxSetupSkill: (name: string, on: boolean) => invoke<BoxSetupView>("box_setup_skill", { name, on }),
  /** Phase 3 setup once: the current screen state, errors and Continue gating. */
  boxSetupState: () => invoke<BoxSetupView>("box_setup_state"),
  cancel: (localId: string) => invoke<TaskView>("cancel_task", { localId }),
  /**
   * Opens the decision box (its own window, `decide`) for a card waiting for B: the only way to pass or decline it
   * (C47, N10). Resolves once the box is open; rejects with `{code, params}`.
   */
  cardBoxOpen: (taskId: string) => invoke<void>("card_box_open", { taskId }),
  /**
   * Re-check a device whose safety code changed: starts a re-verification with its new key and resolves to
   * it, as `reverifyStart` does. The key is trusted only when the fresh words match on both screens.
   */
  confirmPeer: (deviceId: string) => invoke<ReverifyView>("confirm_peer", { deviceId }),
  /**
   * B's sharing over the connector's control socket (#387 PR F3b; ui-contract.md § 5.10). Each resolves to the op's
   * result as the connector gives it and rejects with `{code, params}`. Untrusted text in the answers: `activity.list`'s
   * `text`, `agent_id`, `skill_id` and `requester_label`, and `peers.list`'s `name`. The page passes IDs only:
   * `connectorResume`, `connectorUnpair`, `connectorGrantIssue`, `connectorApproveAndAllow`, `connectorConfigUpdate` and
   * `connectorConfigUndo` ask in a system dialog built in Rust.
   */
  connectorActivity: (recentLimit?: number, recentHours?: number) =>
    invoke<Record<string, unknown>>("connector_activity", {
      recentLimit: recentLimit ?? null,
      recentHours: recentHours ?? null,
    }),
  /**
   * "Approve and stop asking" (#407 part 2): approve the waiting task and re-issue its requester's grant with the task's
   * skill set to `auto`. Only for a task start that names a skill. Pass the `view` on screen and the same `unseenAck` as
   * Approve; Rust reads the task, the grant and a fresh preview, asks B in one system dialog, issues the grant (with
   * `confirmed` only on the yes) and approves the task only once the grant went through. Rejects with `{code, params}`
   * when nothing changed (ui-contract.md § 5.10 lists the codes).
   */
  connectorApproveAndAllow: (taskId: string, decision: { view: string; unseenAck?: boolean }) =>
    invoke<ApprovedAndAllowed>("connector_approve_and_allow", {
      taskId,
      view: decision.view,
      unseenAck: decision.unseenAck === true,
    }),
  /**
   * Undo one settings change (`config.undo`, #387 PR H2), named by a `backup_id` from `config.get`'s `backups`. Rust
   * checks it against a fresh `config.get` (else `bad_request {member: "backup_id"}`) and asks B in a system dialog first;
   * a setting changed by hand since stays as it is.
   */
  connectorConfigUndo: (backupId: string) =>
    invoke<ConfigWritten>("connector_config_undo", { backupId }),
  /**
   * Change the connector's settings (`config.update`, #387 PR H2): `patch` is nested like `connector.toml`, `null` takes a
   * key out. Rust reads a fresh `config.diff` of the same `patch`, asks B in a system dialog built from it, and sends the
   * update with that diff's `preview_id` and `confirmed` only on the yes (there is no `confirmed` argument). Needs the
   * connector's `config_write` feature, else `unknown_command {op}`. Rejects with `{code, params}`
   * (`config_key_refused`, `config_secret_refused`, `config_invalid`, `preview_changed`, `config_write_failed`, a dialog
   * code) when nothing was written.
   */
  connectorConfigUpdate: (patch: Record<string, unknown>) =>
    invoke<ConfigWritten>("connector_config_update", { patch }),
  /**
   * Issue `spec` to the device (`grant.issue`). Rust reads a fresh `grant.preview` of the same `spec`, asks B in a
   * system dialog built from it, and sends the issue with `confirmed` only on the yes (else `not_confirmed` or another
   * dialog code; there is no `confirmed` argument). Copy the shown preview's `base_grant_id` and `base_revision` into
   * `spec` (or `expect_new: true` when it had none), so a grant changed since the page showed it is refused (`superseded`,
   * `stale_revision`, `command_failed`), never widened; with none, Rust sends the dialog's preview's. Read the grants
   * again on `connector-grants-updated`.
   */
  connectorGrantIssue: (deviceId: string, spec: Record<string, unknown>) =>
    invoke<GrantIssued>("connector_grant_issue", { deviceId, spec }),
  /**
   * What issuing `spec` (a `GrantSpec` object, passed on as it is: the connector's parser decides) to the device would
   * change (`grant.preview`; needs the connector's `grant_preview` feature, else `unknown_command {op}`). A read: nothing
   * is signed or stored.
   */
  connectorGrantPreview: (deviceId: string, spec: Record<string, unknown>) =>
    invoke<GrantPreview>("connector_grant_preview", { deviceId, spec }),
  connectorGrantRevoke: (deviceId: string, reason?: string) =>
    invoke<Record<string, unknown>>("connector_grant_revoke", { deviceId, reason: reason ?? null }),
  connectorGrants: () => invoke<Record<string, unknown>>("connector_grants"),
  /** Keep sharing when the app is closed (`on`), or stop and switch off. `connector_app_location {kind}` from a disk image, Downloads or a translocated copy (Windows: Downloads, a network share or the temporary folder). */
  connectorKeepSharing: (on: boolean) => invoke<unknown>("connector_keep_sharing", { on }),
  /** C49: close one notice (`notice.close`), never a question. */
  /** C17: "Check again" on a notice that a person waits to get in for free disk (`notice.check_again`), never a question. */
  connectorNoticeCheckAgain: (notice: string) => invoke<Record<string, unknown>>("connector_notice_check_again", { notice }),
  connectorNoticeClose: (notice: string) => invoke<Record<string, unknown>>("connector_notice_close", { notice }),
  /** C49: the owner's notices (`notices.list`), codes only; `ownerNotices.ts` gives them Dee's words. */
  connectorNotices: () => invoke<Record<string, unknown>>("connector_notices"),
  connectorPause: () => invoke<Record<string, unknown>>("connector_pause"),
  /** C49: the name the owner types for a person ("Add name", `peer.name`); empty takes it away. Stays on this computer. */
  connectorPeerName: (deviceId: string, name: string) =>
    invoke<Record<string, unknown>>("connector_peer_name", { deviceId, name }),
  connectorPeers: () => invoke<Record<string, unknown>>("connector_peers"),
  connectorRemove: () => invoke<unknown>("connector_remove"),
  connectorRestart: () => invoke<ConnectorServiceAction>("connector_restart"),
  connectorResume: () => invoke<Record<string, unknown>>("connector_resume"),
  /** C49 part 4b: end the check `session` ("Cancel"); asks nothing. */
  connectorReverifyCancel: (deviceId: string, session: string) =>
    invoke<Record<string, unknown>>("connector_reverify_cancel", { deviceId, session }),
  /** C49 part 4b: "No, different" in the check `session`; asks nothing (it can only keep or start a pause). */
  connectorReverifyNo: (deviceId: string, session: string) =>
    invoke<Record<string, unknown>>("connector_reverify_no", { deviceId, session }),
  /** C49 part 4b: start a six-word check with `deviceId` ("Check with six words", "Check again"); asks nothing. */
  connectorReverifyStart: (deviceId: string) =>
    invoke<Record<string, unknown>>("connector_reverify_start", { deviceId }),
  /**
   * C49 part 4b: where the owner's six-word check with `deviceId` stands (`reverify.view`), or `check: null`. Read again
   * on `connector-reverify-updated`. The words are in it only while they are compared.
   */
  connectorReverifyView: (deviceId: string) => invoke<ConnectorReverifyView>("connector_reverify_view", { deviceId }),
  /**
   * C49 part 4b: "Yes, the same" in the check `session`. Rust reads the words and the person again, asks in a system
   * dialog ("Were the six words the same?") and sends the match only on its yes. Rejects with `{code, params}`
   * (`reverify_session_mismatch` when the check on screen is no longer the one running, or a dialog code).
   */
  connectorReverifyYes: (deviceId: string, session: string) =>
    invoke<Record<string, unknown>>("connector_reverify_yes", { deviceId, session }),
  connectorStart: () => invoke<ConnectorServiceAction>("connector_start"),
  /** Why sharing cannot start, when the connector said so a moment ago (#1473): `{code}` or null. Read-only. C61: `openclaw_settings_not_removed` also carries `settings`. */
  connectorStartError: () => invoke<{ code: string; settings?: string[] } | null>("connector_start_error"),
  /**
   * The connector as a service (#387 G3; ui-contract.md § 5.7, § 5.10). Rejects with `{code, params}`: the service codes
   * (errors.md § Service codes), the lookup's `data_dir_ambiguous`, `no_connector`, `service_call_timeout {waited_s}`
   * (the call goes on; `connector-state-updated` follows), and for the dialog commands the dialog codes. None takes a
   * path or `confirmed`: install, start and restart ask in a system dialog built in Rust; turn off asks nothing (confirm
   * it on the page in its own words: on macOS and Windows it stays off until turned on, on Linux until the next login).
   */
  connectorState: () => invoke<ConnectorState>("connector_state"),
  /**
   * B's connector status (`status.get`, #387 PR F3a). Rejects with `{code, params}`: the connector's refusal, or why
   * the socket can't be used (ui-contract.md § 5.7 step 3). Read again on `connector-status-updated`.
   */
  connectorStatus: () => invoke<Record<string, unknown>>("connector_status"),
  connectorStopTask: (taskId: string) => invoke<Record<string, unknown>>("connector_stop_task", { taskId }),
  connectorTurnOff: () => invoke<ConnectorServiceAction>("connector_turn_off"),
  connectorUnpair: (deviceId: string) => invoke<Record<string, unknown>>("connector_unpair", { deviceId }),
  /** Writes `text` to the system clipboard in Rust (macOS `NSPasteboard`): resolves or rejects `copy_failed`. Writes only; reads nothing and logs or keeps nothing. */
  copyText: (text: string) => invoke<void>("copy_text", { text }),
  dismissAgentNotice: (deviceId: string, agentId: string, code: string) =>
    invoke<void>("dismiss_agent_notice", { deviceId, agentId, code }),
  /**
   * Dismiss the warning that a device re-issued its grant with more (Mode 2 added, a cap raised). With `shownMs`
   * (the `since_ms` of the notice as shown, or `Date.now()` taken just before `grantNotices()` was called; never
   * the time the window drew it) only a notice that has not changed since goes
   * (`since_ms <= shownMs`, the rule of a send's `notices_shown_ms`); one that changed after it stays, whole, and
   * is still in `grantNotices()`. Without it the notice goes whatever it holds.
   */
  dismissGrantNotice: (deviceId: string, shownMs?: number) =>
    invoke<void>("dismiss_grant_notice", { deviceId, shownMs: shownMs ?? null }),
  /** Dismiss the notice about a device. Changes nothing on that device. */
  dismissOldKeyNotice: (deviceId: string) => invoke<void>("dismiss_old_key_notice", { args: { deviceId } }),
  dismissPeerNotice: (deviceId: string) => invoke<void>("dismiss_peer_notice", { deviceId }),
  /** From earlier tasks of this agent and skill; null with none to go on. */
  estimateCost: (agentKey: string, skillId: string | null) =>
    invoke<Estimate | null>("estimate_cost", { agentKey, skillId }),
  explainReason: (code: string, params?: ReasonParams) =>
    invoke<string | null>("explain_reason", { code, params: params ?? null }),
  /** Batonly's beta terms in the system browser; the address is fixed in Rust (site.rs). */
  feedbackPreview: (text: string) => invoke<FeedbackPreview>("feedback_preview", { text }),
  feedbackSend: (text: string, token: string) => invoke<void>("feedback_send", { text, token }),
  /**
   * Files picked in the dialog that are no longer in the Send dialog (taken
   * off, or the dialog closed; null: all of them): not attachable any more.
   */
  forgetPicks: (paths: string[] | null) => invoke<void>("forget_picks", { paths }),
  /** The dialog closed or another agent was picked: the token's files are no longer attachable. */
  forgetRestore: (token: string) => invoke<void>("forget_restore", { token }),
  friendAgentFinishRemoving: () => invoke<boolean>("friend_agent_finish_removing"),
  friendAgentRemovals: () => invoke<Removal[]>("friend_agent_removals"),
  friendAgentRemove: (owner: string) => invoke<boolean>("friend_agent_remove", { owner }),
  /** C53 (#1454): a press of "Pass to your friend's agent" failed; Rust writes one app.log line naming `code` (a plain code only, else `other`). */
  friendPassFailed: (code: string) => invoke<void>("friend_pass_failed", { code }),
  /** C16 part 4, `main` only: "Check again" when Batonly couldn't check what AI models cost (`friends.check`); `{route_set}`. Rejects `friends_check_busy`, `friends_check_too_soon {retry_after_s}`, `friends_not_served`, `terms_not_accepted`, or why the connector could not be asked. */
  friendsCheckAgain: () => invoke<{ route_set: boolean }>("friends_check_again"),
  /** C16 part 4, `main` only: open the OpenRouter page a key notice's button names (Rust holds the addresses). */
  friendsOpenPage: (page: FriendsPage) => invoke<void>("friends_open_page", { page }),
  /** Devices whose re-issued grant offers more; fetch again on `status-updated`, with the warnings. */
  grantNotices: () => invoke<GrantNotice[]>("grant_notices"),
  /** C53: forget an attempt that ended, once its end was shown. */
  inviteDismiss: (owner: string) => invoke<void>("invite_dismiss", { owner }),
  /** C53: open a friend's invite link in the app (ui-contract.md § 2.2.2); a link that starts nothing comes back `ended` with its code. */
  inviteJoin: (link: string) => invoke<InviteJoinView>("invite_join", { link }),
  /** C53: the attempts kept, newest first. */
  inviteJoins: () => invoke<InviteJoinView[]>("invite_joins"),
  keepValue: (key: string, value: string | null, seq: number) => invoke<void>("keep_value", { key, value, seq }),
  /** Unsent drafts and the pairing name, kept in the data directory (lib/kept.ts, AD-10). */
  keptValues: () => invoke<{ values: Record<string, string>; seq: number }>("kept_values"),
  /** Settings → your own ceiling on every Mode 2 key (limit and life), with the range each may take. */
  keyLimits: () => invoke<KeyLimits>("key_limits"),
  /**
   * Mark a paired device as your own (Mode 3 needs it on both devices). CLOSED: it always rejects with
   * `{code: "needs_confirmation_dialog"}` and changes nothing, because the web view must not be able to set
   * the mark by itself. The mark will be set through the app's system confirmation dialog (ui-contract.md
   * § 2.9.2); until then only `batonly pair own` marks a device.
   */
  markOwnDevice: (deviceId: string) => invoke<void>("mark_own_device", { deviceId }),
  /** C45, `sharing` window only: a card's sentence, as the owner wrote it. */
  offerCardSentence: (skill: string, sentence: SentencePart[]) =>
    invoke<OfferView>("offer_card_sentence", { skill, sentence }),
  /** C44 part 2 (`sharing` only, behind the terms gate): one invite link, taken once, for the clipboard. */
  offerInviteCopy: () => invoke<{ link: string }>("offer_invite_copy"),
  /** C44 part 2 (`sharing` only): what a press of "Copy invite link" needs to know first; reads only. */
  offerInviteFacts: () => invoke<InviteFacts>("offer_invite_facts"),
  /** C44 part 2 (`sharing` only): ends the link just made when copying it failed; takes the link, returns success or failure, never logs or keeps it. */
  offerInviteStop: (link: string) => invoke<void>("offer_invite_stop", { link }),
  /** C44, `sharing` window only: "Your name"; refused `name_empty`, `name_refused`. */
  offerNameSet: (name: string) => invoke<OfferName>("offer_name_set", { name }),
  /** C44, `sharing` window only: one switch, one press, no question; the screen again. */
  offerSwitch: (change: OfferSwitch) => invoke<OfferView>("offer_switch", { change }),
  /** C44, `sharing` window only: "What should your agent offer?" as the connector has it now. */
  offerView: () => invoke<OfferView>("offer_view"),
  /** The agent list may have changed: fetch it again. */
  onAgentsChanged(handler: () => void): Promise<UnlistenFn> {
    return listen(AGENTS_EVENT, () => handler());
  },
  onApprovalsUpdated(handler: (state: ApprovalsState) => void): Promise<UnlistenFn> {
    return listen<ApprovalsState>(APPROVALS_EVENT, (e) => handler(e.payload));
  },
  /** The tray is being checked, went away, or is back (Linux). */
  onBackgroundNote(handler: (note: BackgroundNote) => void): Promise<UnlistenFn> {
    return listen<BackgroundNote>(NOTE_EVENT, (e) => handler(e.payload));
  },
  /** What the connector does for others changed (C46: the owner's three groups): read `connectorActivity` again. */
  onConnectorActivity(handler: () => void): Promise<UnlistenFn> {
    return listen(CONNECTOR_ACTIVITY_EVENT, () => handler());
  },
  onConnectorGrants(handler: () => void): Promise<UnlistenFn> {
    return listen(CONNECTOR_GRANTS_EVENT, () => handler());
  },
  /** C49: the owner's notices changed: read `connectorNotices` again. */
  onConnectorNotices(handler: () => void): Promise<UnlistenFn> {
    return listen(CONNECTOR_NOTICES_EVENT, () => handler());
  },
  /** The connector's paired devices or grants changed (G23S2): read the lists again. */
  onConnectorPeers(handler: () => void): Promise<UnlistenFn> {
    return listen(CONNECTOR_PEERS_EVENT, () => handler());
  },
  /** C49 part 4b: a six-word check changed: read `connectorReverifyView` again. */
  onConnectorReverify(handler: () => void): Promise<UnlistenFn> {
    return listen(CONNECTOR_REVERIFY_EVENT, () => handler());
  },
  /** The connector's state changed (`connector-state-updated`): read what depends on it again. Main window only. */
  onConnectorState(handler: () => void): Promise<UnlistenFn> {
    return listen(CONNECTOR_STATE_EVENT, () => handler());
  },
  /** The connector's status (`connector-status-updated`), the same result as `connectorStatus`. Main window only. */
  onConnectorStatus(handler: (status: unknown) => void): Promise<UnlistenFn> {
    return listen<unknown>(CONNECTOR_STATUS_EVENT, (e) => handler(e.payload));
  },
  /** A notification or the tray asked to open something: take it with `takeOpenTarget`. */
  onOpenTarget(handler: () => void): Promise<UnlistenFn> {
    return listen(OPEN_EVENT, () => handler());
  },
  /** B opened the link B made for someone else on B's own computer: refused; say so. */
  onOwnLink(handler: () => void): Promise<UnlistenFn> {
    return listen(OWN_LINK_EVENT, () => handler());
  },
  /** A pairing link was opened (from a browser, a chat, the other screen): take it with `takePairLink`. */
  onPairLink(handler: () => void): Promise<UnlistenFn> {
    return listen(PAIR_LINK_EVENT, () => handler());
  },
  onPairingChanged(handler: (view: PairingView) => void): Promise<UnlistenFn> {
    return listen<PairingView>(PAIRING_EVENT, (e) => handler(e.payload));
  },
  /** The paired devices may have changed: fetch them again. */
  onPeersChanged(handler: () => void): Promise<UnlistenFn> {
    return listen(PEERS_EVENT, () => handler());
  },
  /** Where an erase is: `asking` while the system dialog is open, `erasing` once it was answered yes. */
  onRelayErasePhase(handler: (phase: "asking" | "erasing") => void): Promise<UnlistenFn> {
    return listen<"asking" | "erasing">(RELAY_ERASE_PHASE_EVENT, (e) => handler(e.payload));
  },
  /** A re-verification changed; the payload is the full list. */
  onReverifyChanged(handler: (views: ReverifyView[]) => void): Promise<UnlistenFn> {
    return listen<ReverifyView[]>(REVERIFY_EVENT, (e) => handler(e.payload));
  },
  /** C47 part C: the key step in the `sharing` window ended; `saved` says how. Main window only (it alone listens). */
  onSharingKeyStep(handler: (saved: boolean) => void): Promise<UnlistenFn> {
    return listen<{ saved: boolean }>(SHARING_KEY_STEP_EVENT, (e) => handler(e.payload?.saved === true));
  },
  /** The warnings may have changed: fetch them again. */
  onStatusChanged(handler: () => void): Promise<UnlistenFn> {
    return listen(STATUS_EVENT, () => handler());
  },
  onTaskUpdated(handler: (task: TaskView) => void): Promise<UnlistenFn> {
    return listen<TaskView>(TASK_EVENT, (e) => handler(e.payload));
  },
  /** C100: a removal began (after the owner's yes on the system question): the device's ID. */
  onUnpairStarted(handler: (peer: string) => void): Promise<UnlistenFn> {
    return listen<{ peer?: unknown }>(UNPAIR_STARTED_EVENT, (e) => {
      if (typeof e.payload?.peer === "string") handler(e.payload.peer);
    });
  },
  onUpdateAvailable(handler: (u: UpdateAvailable) => void): Promise<UnlistenFn> {
    return listen<UpdateAvailable>(UPDATE_EVENT, (e) => handler(e.payload));
  },
  openBetaTerms: () => invoke<void>("open_beta_terms"),
  /** Batonly's privacy notice in the system browser; the address is fixed in Rust (site.rs). */
  openPrivacyNotice: () => invoke<void>("open_privacy_notice"),
  /** Opens batonly.ai/teams in the browser (a fixed address; nothing of the app's goes with it). */
  openTeamsPage: () => invoke<void>("open_teams_page"),
  /** C46, `main`: whether a card can be waiting in the owner's hand ("Ask me before each task" and the count), each `null` when not read. */
  ownerHand: () => invoke<import("./handUnreadable").OwnerHand>("owner_hand"),
  pairCancel: (id: number) => invoke<void>("pair_cancel", { id }),
  pairDecide: (id: number, peer: string, matched: boolean) => invoke<void>("pair_decide", { id, peer, matched }),
  /** The relay a pasted link names (nothing is contacted), or null when it isn't a pairing link. */
  pairLinkRelay: (link: string) => invoke<LinkRelay | null>("pair_link_relay", { link }),
  pairStart: (start: PairStart) => invoke<PairingView>("pair_start", { start }),
  /** The link on screen as an SVG QR code. */
  pairingQr: () => invoke<string | null>("pairing_qr"),
  pairingState: () => invoke<PairingView | null>("pairing_state"),
  /** Paired devices, devices whose safety code changed, and devices that unpaired this one. */
  peers: () => invoke<PeerView[]>("list_peers"),
  /** The system file dialog, run by the Rust side; only files picked here can be attached. */
  pickFiles: () => invoke<Attachment[]>("pick_files"),
  /** The app-wide keep-awake state of Mode 3 turns (ui-contract.md § 2.6.4). */
  powerStatus: () => invoke<PowerStatus>("power_status"),
  /**
   * What `setKeyLimits(change)` would answer now, with nothing set: the ceiling it would store and `tasks_stopping`,
   * the running tasks that would stop. Same checks and `IpcError` codes as `setKeyLimits`. The count is of that
   * moment: `setKeyLimits` answers its own.
   */
  previewKeyLimits: (change: KeyLimitsChange) => invoke<KeyLimitsSet>("preview_key_limits", { change }),
  /**
   * Erase it, for the preview the screen showed (`planId`). The app asks in its own system dialog, built from a fresh
   * preview; there is no way to say "confirmed" from here. Rejects with an `IpcError`: `preview_changed`,
   * `not_confirmed` (and the other dialog codes), `relay_unreachable`, `relay_refused {retry_after_ms}`, `busy`,
   * `relay_unknown`, `partly_erased {…}`, `worker_busy`, `internal`.
   */
  relayErase: (planId: string) => invoke<RelayEraseResult>("relay_erase", { planId }),
  /** Settings → Your data: what erasing this computer's data on the relay would remove or end. Nothing changes. */
  relayErasePreview: () => invoke<RelayErasePreview>("relay_erase_preview"),
  /** Kept for the record: the window no longer calls it; it gets the clock state through `warnings` (`clock_off`). */
  relayStatus: () => invoke<RelayStatus>("relay_status"),
  /**
   * "Edit and send again": the files of the ended task that are still on
   * this computer exactly as it sent them, and a token with which one send
   * to the same agent may attach them. A later call replaces the token.
   */
  restoreFiles: (localId: string) => invoke<RestoredFiles>("restore_files", { localId }),
  /** Send an interrupted task again; resolves to the new attempt. */
  resubmit: (localId: string) => invoke<TaskView>("resubmit_task", { localId }),
  revealResults: (localId: string) => invoke<void>("reveal_results", { localId }),
  /** Running and last re-verifications, one per device. */
  reverifications: () => invoke<ReverifyView[]>("reverifications"),
  /**
   * Cancel the running re-verification `session` (the one shown). Rejects with an `IpcError` and cancels
   * nothing when it is not the device's current session (`reverify_session_mismatch`) or has already ended
   * (`reverify_not_running`).
   */
  reverifyCancel: (deviceId: string, session: string) => invoke<void>("reverify_cancel", { deviceId, session }),
  /** Match (`matched`) or Doesn't match on the words of `session`. */
  reverifyDecide: (deviceId: string, session: string, matched: boolean) =>
    invoke<void>("reverify_decide", { deviceId, session, matched }),
  /**
   * Take the finished re-verification `session` off the list. Rejects with an `IpcError` and changes nothing
   * when it is still running (`reverify_running`) or is not the device's current session
   * (`reverify_session_mismatch`).
   */
  reverifyDismiss: (deviceId: string, session: string) => invoke<void>("reverify_dismiss", { deviceId, session }),
  /** Answer the request `session` that was shown: `accept` only when the other user is with this one now. */
  reverifyRespond: (deviceId: string, session: string, accept: boolean) =>
    invoke<void>("reverify_respond", { deviceId, session, accept }),
  /**
   * Start re-verifying a paired device (both users present or on a call). Resolves to the new
   * re-verification; `reverifications()` holds it by then.
   */
  reverifyStart: (deviceId: string) => invoke<ReverifyView>("reverify_start", { deviceId }),
  /** Throw it away while nothing was sent (`discardable`). `not_discardable`, `no_rotation`. */
  rotationDiscard: () => invoke<void>("rotation_discard"),
  /** Stop waiting for one device the rotation waits for (system dialog). `not_waiting`, `not_a_rotation_peer`, `no_rotation`. */
  rotationExcludePeer: (deviceId: string) => invoke<Rotation>("rotation_exclude_peer", { args: { deviceId } }),
  /** Carry it on as far as it can now; safe to repeat. Rejects as `rotationStart`, plus `no_rotation`. */
  rotationResume: () => invoke<Rotation>("rotation_resume"),
  /**
   * Replace this computer's device key. Takes nothing: the app asks in its own system dialog and the backend dials
   * the rotation's own relay; there is no way to say "confirmed" or name a relay from here. Rejects with an `IpcError`:
   * `not_confirmed` (and the other dialog codes), `rotation_under_way`, `relay_unknown`, `relay_unreachable`,
   * `rotation_timeout`, `rotation_clock_behind {until}`, `rotation_clock_ahead`, `rotation_too_large`,
   * `rotation_cleanup`, `rotation_pairing_running`, `rotation_other_relay`, `no_paired_device`, `plan_changed`,
   * `terms_not_accepted`, `busy`, `worker_busy`, `internal`.
   */
  rotationStart: () => invoke<RotationStarted>("rotation_start"),
  /** Settings → This computer's key: the rotation (or none) and the old-key notices that stay until dismissed. */
  rotationStatus: () => invoke<RotationState>("rotation_status"),
  /** Save a friend's piece where the person chooses (the system save dialog in Rust); true when written, false when cancelled. */
  savePiece: (file: { name: string; text: string }) => invoke<boolean>("save_piece", { name: file.name, text: file.text }),
  /**
   * `restore`: the token `restoreFiles` gave, when the request attaches an earlier task's files. Rejects with an
   * `IpcError` where the error has a code, among them `spend_cap_missing {field, mode}`, `spend_over_ceiling {field, value, limit}`,
   * `ceiling_unreadable`, `file_not_picked {name}`, `restore_on_follow_up`, `restore_in_use`, `file_missing {name}`,
   * `file_changed {name}`, `file_linked {name}`, `mode3_needs_own_device {missing}` and the starter codes. Any
   * other failure, such as a picked path that is not a regular file, rejects with a string.
   */
  send: (request: SendTaskRequest, restore: string | null = null) =>
    invoke<TaskView>("send_task", { request, restore }),
  /**
   * "Send again, you pay": the ended free task `localId` as a new task A pays for, in the same conversation, with
   * `caps` (A's own spend cap, within the key ceiling). The old task stays. Rejects with English text, or an
   * `IpcError` (`spend_cap_missing`, `spend_over_ceiling`, `ceiling_unreadable`).
   */
  sendAgainYouPay: (localId: string, caps: Caps) => invoke<TaskView>("send_again_you_pay", { localId, caps }),
  /** Turn it on with the spend cap of each task it sends (and, optionally, a rolling 24 h total), or off with null. */
  setAutoPay: (spendUsd: string | null, dailyUsd: string | null) =>
    invoke<void>("set_auto_pay", { spendUsd, dailyUsd }),
  /** `seq` numbers the changes: the Rust side drops one that arrives after a newer one, so the last click wins. */
  setKeepRunning: (keep: boolean, seq: number) => invoke<BackgroundSettings>("set_keep_running", { keep, seq }),
  /**
   * Set that ceiling; resolves to it as set, with `tasks_stopping`: running tasks left no key that can still spend
   * (a key that can't be lowered is switched off; one that already spent the new ceiling is held to what it spent).
   * A running task whose key only gets a lower limit goes on and is not counted. Rejects with an `IpcError`
   * (`KeyLimitsErrorCode`). Lowering it lowers the spend caps of running tasks above it (their `task-updated` events
   * follow).
   */
  setKeyLimits: (change: KeyLimitsChange) => invoke<KeyLimitsSet>("set_key_limits", { change }),
  /** G8: the health check as codes, for `checkWords`. */
  shareCheck: () => invoke<ShareCheck>("share_check"),
  /**
   * Phase 2B (epic #1191): registered by G0 (#1169); every one answers
   * `{code: "not_built"}` until its issue builds it.
   */
  /** G8: what this computer has (G2's values); reads only. */
  shareDetect: () => invoke<ShareDetected>("share_detect"),
  /** #1342: choose the Hermes program for the setup: a row of the last search, or the system's file window (Rust runs it). `null`: closed with nothing. */
  shareHermesChoose: (from: HermesFrom) => invoke<HermesChecked | null>("share_hermes_choose", { from }),
  /** #1342: the saved Hermes program as it is now (at most once a minute); `null` when none is saved. */
  shareHermesSaved: () => invoke<SavedHermesState | null>("share_hermes_saved"),
  /** #1342: change the saved Hermes program (Settings, or the warning); asks first when sharing is on. `null`: closed with nothing. */
  shareHermesSet: (from: HermesFrom) => invoke<HermesSetResult | null>("share_hermes_set", { from }),
  /**
   * G8: the Hermes model key's value, once; no question (C47 part C): the `sharing` window only (`wrong_window` elsewhere).
   * `{saved: true, serviceHoldsKey?}`: `serviceHoldsKey` is true when an older
   * service file still holds the key in clear, so the service must be
   * installed again (it is refused until then: `service_unit_unsafe`).
   */
  shareKeySave: (key: string) =>
    invoke<{ saved: true; serviceHoldsKey?: boolean; restarted?: false; restartCode?: string }>("share_key_save", {
      args: { key },
    }),
  /** C61: "Put them back"; also `share_put_back_failed {cause, copy}`. */
  shareOpenclawPutBack: () => invoke<{ put_back: true }>("share_openclaw_put_back"),
  /** C61: whether the last put-back of what sharing changed on the owner's own OpenClaw agents failed. Read-only. */
  shareOpenclawPutBackFailed: () => invoke<{ failed: boolean }>("share_openclaw_put_back_failed"),
  /** #1516: remove what OpenClaw's setup left that the check offers; a system question first. */
  shareOpenclawRemoveDefaults: () => invoke<{ removed: string[] }>("share_openclaw_remove_defaults"),
  /** #1516: put OpenClaw's settings back from the backup a failed removal named; a system question first. */
  shareOpenclawRestoreSettings: (backup: string) =>
    invoke<{ restored: true }>("share_openclaw_restore_settings", { args: { backup } }),
  shareOpenclawSaved: () => invoke<SavedOpenclawState>("share_openclaw_saved"),
  /**
   * The own-devices confirmation (G21): with `providers` (codes from the check's `subscription_login_warning`) it
   * records that the person ticked the box and gives the record back; without, it reads it (`null` when none).
   */
  shareOwnDevices: (providers?: string[], agentVersion?: string | null) =>
    invoke<OwnDevicesRecord | null>("share_own_devices", { providers: providers ?? null, agentVersion: agentVersion ?? null }),
  /** Ends an invitation an earlier run left open; `held` while it stays open (G14A1-2). */
  sharerPairClearLeftOver: () => invoke<{ held: boolean }>("sharer_pair_clear_left_over"),
  /** C47 part C: close the `sharing` window, if open (the main window's key step ended without it). Only closes. */
  sharingClose: () => invoke<void>("sharing_close"),
  /** C47 part C, `sharing` window only: the key step ended (`saved`: Continue, else Not now); the window closes. */
  sharingKeyDone: (saved: boolean) => invoke<void>("sharing_key_done", { saved }),
  /**
   * C47 part C: open the `sharing` window, the only one that may save a key (with no question), on `what`, a form of
   * the AI key box (C16 part 2): "key" (the setup's step) and "ai_key_add" its Save form, "ai_key_change" its Change
   * form, "ai_key_copy" its "Save and copy invite link" form; or "offer", C44's screen, or "six_words", C15's switch. Called from the main window; it saves nothing itself.
   */
  sharingOpen: (what: SharingShows) => invoke<void>("sharing_open", { what }),
  /** C44: opens `sharing` on the offer screen by itself, only the first time a working agent is found while nobody has access. */
  sharingOpenFirst: (nobody: boolean) => invoke<boolean>("sharing_open_first", { nobody }),
  /** C16 part 2, `sharing` window only: open one of the box's two OpenRouter pages (Rust holds the addresses). */
  sharingOpenPage: (page: "keys" | "terms") => invoke<void>("sharing_open_page", { page }),
  /**
   * C44 part 2b, `sharing` window only: `{shares, other}` when both agent programs are found and sharing was never set
   * up on this computer, else null. Starts the programs' version checks (`share_detect_busy` while another runs).
   */
  sharingPrograms: () => invoke<Programs>("sharing_programs"),
  /** C52: "Remove everyone's access": every link stops, every friend is removed; own devices stay. `remaining`: device IDs still in. */
  sharingRemoveAll: () => invoke<{ removed: number; remaining: string[] }>("sharing_remove_all"),
  /** C15, `sharing` window only: the switch's state. */
  /** C44 part 2 (`sharing` only): "See why": the main window on Settings, Sharing, which says the cause. */
  sharingSeeWhy: () => invoke<void>("sharing_see_why"),
  /** Item 895, `sharing` window only: "Show these settings": `main` opens on "Is everything ready?" (`ShareAgain` at its check). */
  sharingShowCheck: () => invoke<void>("sharing_show_check"),
  /** Legacy box setup prompt, `sharing` window only: "Continue": `main` opens on the box setup screen. */
  sharingShowBoxSetup: () => invoke<void>("sharing_show_box_setup"),
  sharingSixWords: () => invoke<{ on: boolean }>("sharing_six_words"),
  /** C15, `sharing` window only: on or off, one press, no question. */
  sharingSixWordsSet: (on: boolean) => invoke<{ on: boolean }>("sharing_six_words_set", { on }),
  /** C106 (#1853): the same answer for the `sharing` window, whose capability grants it no `main` command. */
  sharingStartError: () => invoke<{ code: string; settings?: string[] } | null>("sharing_start_error"),
  /**
   * C44 part 3b: "Turn sharing on" on "Share your agent", the `sharing` window only (`wrong_window` elsewhere). Rust
   * asks its one system question, then sets up (only when not set up), checks and installs. `{on: true}`, or
   * `{on: false, check}` when the check did not pass, `{on: false, own}` or `{on: false, subscription}` when it stopped
   * for a subscription sign-in (G21); the question's codes (`not_confirmed`…) and the steps' codes. `own`: this press
   * is the own-devices screen's Continue. `program` (C44 part 2b): the program "Share your agent"'s line names; Rust
   * uses it only while nothing is set up, and only when it is still ready (else `share_nothing_ready` naming it).
   */
  sharingTurnOn: (own: boolean, program?: Program) =>
    invoke<TurnedOn>("sharing_turn_on", program === undefined ? { own } : { own, program }),
  /** `sharing` window only: what `main` asked it to show (C15), the key box's form, the runtime it speaks of, and the most a card may cost (C16 part 2). */
  sharingView: () => invoke<SharingView>("sharing_view"),
  /** C15: turn it on, from `main` (it narrows: one press, no question). Off is `sharing` only. */
  sixWordsOn: () => invoke<{ on: boolean }>("six_words_on"),
  /** C15: whether "Always check new people with six words" is on (from `main`). */
  sixWordsState: () => invoke<{ on: boolean }>("six_words_state"),
  /** What a notification click or a tray menu line asked to open, if anything (taken once). */
  takeOpenTarget: () => invoke<OpenTarget | null>("take_open_target"),
  /** A `batonly://pair#…` link opened before the window listened, if any. */
  takePairLink: () => invoke<string | null>("take_pair_link"),
  task: (localId: string) => invoke<TaskView>("get_task", { localId }),
  tasks: () => invoke<TaskView[]>("list_tasks"),
  /** First run (D4): the terms version to ask about, and whether this computer accepted it. Local only. */
  termsStatus: () => invoke<TermsStatus>("terms_status"),
  /** Withdraw the mark. Always allowed; Mode 3 between the two devices ends at once. */
  unmarkOwnDevice: (deviceId: string) => invoke<void>("unmark_own_device", { deviceId }),
  /** Unpair; for a device whose safety code changed and isn't confirmed, "the codes don't match". */
  unpair: (deviceId: string) => invoke<void>("unpair_peer", { deviceId }),
  /** A newer version, if this build has an updater and one exists. */
  updateCheck: () => invoke<UpdateAvailable | null>("update_check"),
  /** Download, verify against the release key, install and restart. */
  updateInstall: () => invoke<void>("update_install"),
  /** What the updater has seen and noticed this run; fetch again on `status-updated`. */
  updateStatus: () => invoke<UpdateStatus>("update_status"),
  vitalsNote: (event: VitalsNote) => invoke<unknown>("vitals_note", { event }),
  vitalsResetId: () => invoke<VitalsStatus>("vitals_reset_id"),
  vitalsSet: (enabled: boolean) => invoke<VitalsStatus>("vitals_set", { enabled }),
  vitalsStatus: () => invoke<VitalsStatus>("vitals_status"),
  warnings: () => invoke<WarningsView>("warnings"),
  webSearchAdd: (key: string) => invoke<{ key: true }>("web_search_add", { args: { key } }),
  webSearchOpenPage: (page: "sign_up" | "terms") => invoke<void>("web_search_open_page", { page }),
  webSearchRemove: () => invoke<{ key: false }>("web_search_remove"),
  /** Web search (C63; the `sharing` window only, `web_search.rs`). The key goes in once and never comes back. */
  webSearchState: () => invoke<WebSearchState>("web_search_state"),
};
