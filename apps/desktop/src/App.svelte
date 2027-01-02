<script lang="ts">
  import { onMount, tick } from "svelte";
  import { api } from "./lib/api";
  import { backgroundNoteText, nextNote, resolveTarget, sharingSettingsStep } from "./lib/background";
  import { inboxOrder, quotedDevice } from "./lib/format";
  import { REVERIFY_START_FAILED, reverifyBanner, running, wereWordsRendered } from "./lib/reverify";
  import { updateErrorText, updateNoticeText } from "./lib/updateError";
  import { GrantNotices } from "./lib/grantNotices.svelte";
  import { AgentNotices, noticeViews } from "./lib/agentNotices.svelte";
  import { loadKept } from "./lib/kept";
  import { clearDraftsOfDevices, pruneDrafts, unpairedDevices } from "./lib/resend";
  import { upsertTask, upsertTasks } from "./lib/tasks";
  import type {
    AgentSummary,
    AppInfo,
    ApprovalsState,
    BackgroundNote,
    PeerView,
    RelayStatus,
    ReverifyView,
    RotationState,
    TaskView,
    UpdateAvailable,
    UpdateStatus,
  } from "./lib/types";
  import ClockBanner from "./components/ClockBanner.svelte";
  import GrantNoticeList from "./components/GrantNoticeList.svelte";
  import AgentNoticeList from "./components/AgentNoticeList.svelte";
  import MyAgentPage from "./components/MyAgentPage.svelte";
  import BoxSetup from "./components/BoxSetup.svelte";
  import SideList, { type MainView } from "./components/SideList.svelte";
  import { allEmpty, ownerGroups, type ActivityLike, type ApprovalLike } from "./lib/ownerCards";
  import { handUnreadable, type OwnerHand } from "./lib/handUnreadable";
  import { personName } from "./lib/personName";
  import FeedbackSheet from "./components/FeedbackSheet.svelte";
  import RelayEraseSheet from "./components/RelayEraseSheet.svelte";
  import RotationSheet from "./components/RotationSheet.svelte";
  import PairDialog from "./components/PairDialog.svelte";
  import FriendsAgent from "./components/FriendsAgent.svelte";
  import ApprovalsDialog from "./components/ApprovalsDialog.svelte";
  import PeersDialog from "./components/PeersDialog.svelte";
  import ReverifyDialog from "./components/ReverifyDialog.svelte";
  import SettingsDialog from "./components/SettingsDialog.svelte";
  import ShareWhere from "./components/ShareWhere.svelte";
  import VitalsConsent from "./components/VitalsConsent.svelte";
  import ShareDevices from "./components/ShareDevices.svelte";
  import ShareRemove from "./components/ShareRemove.svelte";
  import ShareAgain from "./components/ShareAgain.svelte";
  import { shareFlowApi } from "./lib/shareFlowApi";
  import MyAgentStart from "./components/MyAgentStart.svelte";
  import HermesSavedNotice from "./components/HermesSavedNotice.svelte";
  import OpenclawSavedNotice from "./components/OpenclawSavedNotice.svelte";
  import OwnerNoticeList from "./components/OwnerNoticeList.svelte";
  import PersonPage from "./components/PersonPage.svelte";
  import CheckBox from "./components/CheckBox.svelte";
  import { noCheckInBrowser, type PersonRow } from "./lib/personCheck";
  import FriendsNotice from "./components/FriendsNotice.svelte";
  import FailureBox from "./components/FailureBox.svelte";
  import { openFailure } from "./lib/sharingOpenFailure";
  import { needsSharingState, openCardLine } from "./lib/openCardLine";
  import { failureFor, type Failure } from "./lib/failure";
  import type { SharingShows } from "./lib/api";
  import { OWN_LINK_LINE, canShareFromHere, platformOf, shareDoor, sharingState, turnOnFromApprovals } from "./lib/shareFlow";

  let tasks = $state<TaskView[]>([]);
  let agents = $state<AgentSummary[]>([]);
  let info = $state<AppInfo | null>(null);
  let selectedId = $state<string | null>(null);
  let pairing = $state(false);
  // Paired devices; a changed safety code or an unpairing by the other side
  // is shown as a banner until dealt with.
  let peers = $state<PeerView[]>([]);
  let showPeers = $state(false);
  // A paired device whose encryption key can't be used: it needs pairing again, and no re-check can help.
  const needsPairing = (p: PeerView) =>
    p.key_invalid && (p.status === "paired" || p.status === "unverified" || p.status === "safety_code_changed");
  const keyInvalid = $derived(peers.filter(needsPairing));
  // A changed key whose re-check is running has that re-check's banner (or dialog) instead.
  const codeChanged = $derived(
    peers.filter(
      (p) =>
        p.status === "safety_code_changed" &&
        !needsPairing(p) &&
        !reverifies.some((v) => v.device_id === p.device_id && running(v)),
    ),
  );
  // Re-checks of safety words with paired devices (ui-contract.md § 2.9.1):
  // the full list, as the backend last sent it.
  let reverifies = $state<ReverifyView[]>([]);
  let reverifiesAsked = 0;
  async function refreshReverifies() {
    const ask = ++reverifiesAsked;
    try {
      const latest = await api.reverifications();
      // An event that arrived meanwhile is newer: keep it.
      if (ask === reverifiesAsked) reverifies = latest;
    } catch {
      // The warnings banner says what's wrong.
    }
  }
  // The device whose re-check is open in its dialog. A request from the
  // other device never opens it by itself: it is a banner until the user
  // presses it, so no key on its way elsewhere answers it.
  let rechecking = $state<{ deviceId: string; name: string | null } | null>(null);
  // The device a re-check is being asked for, and the session it had before:
  // asking is over when its new one arrives (the reply to the command can
  // come before the list does), or after a moment without one.
  let asking = $state.raw<{ deviceId: string; before: string | null } | null>(null);
  const ASK_WAIT_MS = 5000;
  $effect(() => {
    const a = asking;
    if (!a) return;
    const v = reverifies.find((r) => r.device_id === a.deviceId);
    if (v && v.session !== a.before) asking = null;
  });
  let recheckError = $state<string | null>(null);
  // While a new re-check is being asked for, the one it replaces is not shown as current.
  const recheckView = $derived.by(() => {
    if (!rechecking) return null;
    const v = reverifies.find((r) => r.device_id === rechecking?.deviceId) ?? null;
    if (v && asking?.deviceId === v.device_id && v.session === asking.before) return null;
    return v;
  });
  // Flagged pairs: tasks from or to them are paused until a re-check matches.
  // The banner stays up unless a re-check with the device is running: an ended one doesn't unpause anything.
  const unverifiedPeers = $derived(
    peers.filter(
      (p) =>
        p.status === "unverified" && !needsPairing(p) && !reverifies.some((v) => v.device_id === p.device_id && running(v)),
    ),
  );
  const needsRecheck = $derived(
    peers.some((p) => p.status === "unverified" || p.status === "safety_code_changed" || needsPairing(p)),
  );
  // The re-checks not open in the dialog: each is a banner that opens it.
  const reverifyBanners = $derived(reverifies.filter((v) => v.device_id !== rechecking?.deviceId));

  /**
   * Open the re-check with a device, asking for one unless one is going.
   * An outcome that hasn't been dismissed is opened first, never replaced
   * unseen: a new re-check starts from there (`fresh`).
   */
  async function recheck(deviceId: string, name: string | null = null, fresh = false) {
    const peer = peers.find((p) => p.device_id === deviceId);
    rechecking = { deviceId, name: name ?? peer?.name ?? null };
    recheckError = null;
    const current = reverifies.find((v) => v.device_id === deviceId);
    if (asking?.deviceId === deviceId || running(current)) return;
    if (current?.stage === "done" && !fresh) return;
    const ask = { deviceId, before: current?.session ?? null };
    asking = ask;
    try {
      // A changed safety code is re-checked with the device's new key.
      await (peer?.status === "safety_code_changed" ? api.confirmPeer(deviceId) : api.reverifyStart(deviceId));
      await refreshReverifies();
      setTimeout(() => {
        if (asking === ask) asking = null;
      }, ASK_WAIT_MS);
    } catch (e) {
      if (asking === ask) asking = null;
      // The backend's sentence is never shown: the app's own words.
      if (rechecking?.deviceId === deviceId) recheckError = REVERIFY_START_FAILED;
    }
  }
  const unpairedBy = $derived(peers.filter((p) => p.status === "unpaired_by_peer"));
  const unpairRefused = $derived(peers.filter((p) => p.status === "unpair_unconfirmed"));
  const usable = $derived(agents.filter((a) => !a.unverified));
  // B's side: tasks waiting for this computer's approval (#16).
  let approvals = $state<ApprovalsState | null>(null);
  let approvalsEvent = false;
  let approving = $state(false);
  // Said at the top of Approvals when its "Turn sharing on" could not open the sharing screens (#1326).
  let approvalsNote = $state<string | null>(null);
  // C46: the main window, sorted by whose hand each card is in. "My agent" first, chosen when the app opens.
  let view = $state<MainView>("my-agent");
  // C44 part 3a: a press in "My agent" hands over to today's share screens, unless a share screen or another dialog
  // is open.
  function handOver(to: "where" | "again") {
    if (share === null && document.querySelector("dialog[open]") === null) share = to;
  }
  // "What can friends ask for?" on C46's page does what MyAgentStart's does: the `sharing` window on the offer screen.
  // C44 part 2: the button that was "Pair someone" on "Sharing is on" ("What can friends ask for?" now) opens the sharing window's offer screen, where "Copy invite link"
  // is the one way to make a link (the old link dialog, ShareInvite, and the grant screen after it are gone).
  // #1842: an open of the `sharing` window that failed is said (the words `failureFor` has), not dropped; "Try again"
  // opens the same step again. The Rust side writes the reason to app.log.
  let openFailed = $state<Failure | null>(null);
  let openFailedWhat = $state<SharingShows>("offer");
  function openSharing(what: SharingShows) {
    openFailed = null;
    void Promise.resolve()
      .then(() => api.sharingOpen(what))
      .catch((e) => {
        openFailed = openFailure(e);
        openFailedWhat = what;
      });
  }
  function pairNew() {
    share = null;
    openSharing("offer");
  }
  function offers() {
    openSharing("offer");
  }
  // What the connector does for others (`activity.list`) and who has access (`peers.list`), as the connector
  // gives them; null until read, or when no connector runs here.
  let activity = $state<ActivityLike | null>(null);
  let ownerPeers = $state<PersonRow[]>([]);
  // C49 part 4c: the people who joined in a browser, where no six-word check is offered (the beta; C40's
  // `browser_check` from the connector lifts it).
  // Unknown (null) until the people list is read once: no notice offers a six-word check before.
  let ownerPeersRead = $state(false);
  const browserPeers = $derived(
    ownerPeersRead ? ownerPeers.filter((r) => noCheckInBrowser(r)).map((r) => r.peer) : null,
  );
  // C49 part 4b: the six-word box, over any view (a person's page, a notice).
  let checking = $state<{ row: PersonRow; again: boolean } | null>(null);
  function openCheck(device: string, again: boolean) {
    const row = ownerPeers.find((r) => r.peer === device);
    if (row) checking = { row, again };
  }
  let ownerNow = $state(Date.now());
  let activityAsked = 0;
  let needsSignIn = $state(false);
  async function refreshActivity() {
    const ask = ++activityAsked;
    try {
      // Up to 200 ended cards of the last day (the op's most), so "Finished today" leaves none out.
      const a = (await api.connectorActivity(200, 24)) as ActivityLike;
      if (ask !== activityAsked) return;
      activity = a;
      if (a?.recent?.some((task) => task.reason === "sign_in_required")) {
        const status = await api.boxSetupState();
        if (ask === activityAsked) {
          needsSignIn = status.sign_in.state === "signed_out" || status.sign_in.state === "needs_attention";
        }
      } else {
        needsSignIn = false;
      }
    } catch {
      // No connector here, or a read failed (a restart): keep what the last read showed.
    }
  }
  let ownerPeersAsked = 0;
  async function refreshOwnerPeers() {
    const ask = ++ownerPeersAsked;
    try {
      const r = await api.connectorPeers();
      if (ask === ownerPeersAsked) {
        ownerPeers = Array.isArray(r.peers) ? (r.peers as typeof ownerPeers) : [];
        ownerPeersRead = true;
      }
    } catch {
      // Kept as last read.
    }
  }
  // A person's page whose person is gone (removed) goes back to "My agent".
  $effect(() => {
    if (view.startsWith("person:") && !people.some((p) => `person:${p.device}` === view)) view = "my-agent";
  });
  // The people at the side: friends only (not this owner's own devices), named through personName.
  const people = $derived(
    ownerPeers
      .filter((p) => !p.own_device && typeof p.peer === "string")
      .map((p) => ({ device: p.peer, name: personName({ typedName: p.typed_name, kind: p.kind }) })),
  );
  const owner = $derived(
    ownerGroups((approvals?.items ?? []) as unknown as ApprovalLike[], activity, ownerNow, undefined, needsSignIn),
  );
  // "Stop" (C46): one press, no question; `task.stop` ends the agent's work and nothing else (N10: no pass or
  // decline from this window).
  // "Finished today" and "since" follow the clock.
  $effect(() => {
    const t = setInterval(() => (ownerNow = Date.now()), 60_000);
    return () => clearInterval(t);
  });
  // While the approvals list cannot be read, a line at the top of "In your hand", unless it is known that
  // no card can be waiting (the switch reads off and the count reads zero). What could not be read is never zero.
  let ownerHand = $state<OwnerHand | null>(null);
  let ownerHandAsked = 0;
  async function refreshOwnerHand() {
    const asked = ++ownerHandAsked;
    let hand: OwnerHand = { askEachTask: null, cardsWaiting: null };
    try {
      hand = await api.ownerHand();
    } catch {
      // Not read: both unknown.
    }
    if (asked === ownerHandAsked) ownerHand = hand;
  }
  const approvalsProblem = $derived(approvals?.available ? (approvals.problem ?? null) : null);
  // Read again at each approvals change and each minute while the list cannot be read, so a reading that hid the
  // line is never older than a minute; forgotten once the list reads, so the next problem starts from "unknown".
  $effect(() => {
    void approvals;
    void ownerNow;
    if (approvalsProblem) void refreshOwnerHand();
    else {
      ownerHandAsked++;
      ownerHand = null;
    }
  });
  const handLine = $derived(handUnreadable(approvalsProblem, ownerHand));
  // Bumped by each "approvals-updated" event: a "Check again" answer older than one is not kept.
  let approvalsSeen = 0;
  // "Check again": read the list again; a check that fails too leaves the line as it is.
  async function checkHandAgain() {
    const seen = approvalsSeen;
    try {
      const st = await api.approvals();
      // A new list reads the facts again (the effect above).
      if (seen === approvalsSeen) return void (approvals = st);
    } catch {
      // The line stays.
    }
    if (approvalsProblem) await refreshOwnerHand();
  }
  async function stopCard(taskId: string) {
    try {
      await api.connectorStopTask(taskId);
    } catch {
      // The row stays; the next activity read shows where the card stands.
    }
    await refreshActivity();
  }
  async function signInAgain() {
    const result = await api.boxSetupReSignIn();
    if (result.sign_in.state === "signed_in") needsSignIn = false;
    await refreshActivity();
  }
  // A pairing link opened from outside, numbered so the dialog handles
  // each one once.
  let pairLink = $state<{ link: string; seq: number } | null>(null);
  let linkSeq = 0;
  async function takePairLink() {
    try {
      const link = await api.takePairLink();
      if (!link) return;
      // A real link is in hand: the note about our own is out of date.
      ownLinkNote = false;
      pairLink = { link, seq: ++linkSeq };
      pairing = true;
    } catch {
      // Paste it instead.
    }
  }
  // B opened the link B made for someone else, on B's own computer (G9).
  let ownLinkNote = $state(false);
  let showSettings = $state(false);
  // The sharing icon's "See why…" (#1316, C52): Settings opens at Sharing once the window's data is loaded and
  // nothing else is open (`sharingSettingsStep`); until then it waits, and the window is already in front. It opens a
  // page and nothing more.
  let wantSharingSettings = $state(false);
  // Given up after this long (as the Rust side gives up waiting for a system question): Settings never opens unasked
  // much later, when the person closes something unrelated.
  const SHARING_WAIT_MS = 10 * 60 * 1000;
  let sharingWantedAt = $state(0);
  // Bumped to bring Settings' Sharing part into view (at its opening, or when Settings is already open).
  let sharingAsked = $state(0);
  // Settings closed (by the person or for one of its sheets): a later opening starts at the top as usual.
  $effect(() => {
    if (!showSettings) sharingAsked = 0;
  });
  $effect(() => {
    if (!wantSharingSettings) return;
    const step = () => {
      const open = [...document.querySelectorAll("dialog[open]")];
      const settingsOpen = showSettings || open.some((d) => d.hasAttribute("data-settings-dialog"));
      const s = sharingSettingsStep({
        loaded: info !== null,
        settingsOpen,
        otherDialogOpen: open.some((d) => !d.hasAttribute("data-settings-dialog")),
        sharingBusy: doorReading || share !== null,
      });
      if (s === "wait") return false;
      wantSharingSettings = false;
      sharingAsked++;
      if (s === "open") showSettings = true;
      return true;
    };
    if (step()) return;
    // Tried again whenever a dialog opens or closes (the effect itself runs again when the data loads or a sharing
    // step ends), until the wait is given up.
    const watch = new MutationObserver(() => {
      if (step()) watch.disconnect();
    });
    watch.observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ["open"] });
    const giveUp = setTimeout(() => (wantSharingSettings = false), Math.max(0, sharingWantedAt + SHARING_WAIT_MS - Date.now()));
    return () => {
      watch.disconnect();
      clearTimeout(giveUp);
    };
  });
  // Usage counts: asked once, after the terms (G22b).
  let askVitals = $state(false);
  // "Share an agent from this computer": screens 1-3, 4-5, 6 (#1182, #1184).
  // G28-S1: while sharing runs it opens "Sharing is on". G27: a set-up folder with no running service (what a removal leaves) goes to "Turn sharing on"; the setup
  // would refuse it as `share_already_set_up`. An unreadable state with a service opens the sharing view (G28b); a read that fails goes to the setup.
  // G14A4-2: the read can take seconds. One press at a time, and its answer is
  // dropped if another screen was opened meanwhile.
  // State (#1316): its end lets a waiting Settings, Sharing open.
  let doorReading = $state(false);
  let doorPassed = 0;
  // True when a share screen opened.
  async function openShare(): Promise<boolean> {
    if (doorReading || share !== null) return false;
    doorReading = true;
    const passed = doorPassed;
    try {
      const to = await shareDoor(shareFlowApi.canSetUpAgain, shareFlowApi.showsSharing);
      // Never over another dialog, whichever it is (G28c-N6).
      if (passed === doorPassed && share === null && document.querySelector("dialog[open]") === null) {
        // C44 part 3b: what was the setup is the `sharing` window's "Share your agent", the only place that sets
        // sharing up.
        if (to === "setup") {
          openSharing("turn_on");
          return true;
        }
        share = to;
        return true;
      }
      return false;
    } finally {
      doorReading = false;
    }
  }
  let share = $state<null | "where" | "remove" | "again" | "on" | "devices">(null);
  $effect(() => {
    if (share !== null || showSettings) doorPassed++;
  });
  // The tray is being checked or went away (Linux): said until the tray
  // is back or the note is dismissed.
  let trayNote = $state<BackgroundNote | null>(null);
  const trayNoteText = $derived(backgroundNoteText(trayNote));
  // A notification was clicked, or a line of the tray menu: open what it
  // names. The Rust side has already brought the window to the front.
  async function takeOpenTarget() {
    try {
      const opened = await resolveTarget(await api.takeOpenTarget(), tasks, api.task);
      if (opened.open === "task") {
        upsert(opened.task);
        selectedId = opened.task.local_id;
        view = "friends-agent";
      } else if (opened.open === "approvals") {
        approving = true;
      } else if (opened.open === "hand") {
        // Several cards wait (#1450): "In your hand", on "My agent".
        view = "my-agent";
      } else if (opened.open === "sharing_settings") {
        sharingWantedAt = Date.now();
        wantSharingSettings = true;
      } else if (opened.open === "share_check") {
        // "Show these settings" in the sharing window. "Is everything ready?" with its check, never over another
        // dialog or a share screen (then the window is only in front).
        if (share === null && !showSettings && document.querySelector("dialog[open]") === null) share = "again";
      } else if (opened.open === "box_setup") {
        // A legacy box setup record: "Continue" opens the setup screen, never over another dialog or share screen.
        if (share === null && !showSettings && document.querySelector("dialog[open]") === null) view = "box-setup";
      }
    } catch {
      // The window is in front; the inbox shows the task.
    }
  }
  let update = $state<UpdateAvailable | null>(null);
  let installing = $state(false);
  let updateError = $state<string | null>(null);
  // What the updater has seen this run (#855, #856): shown in Settings, and its notices with an update offered.
  // Fetched again on "status-updated"; nothing without an updater.
  let updateStatus = $state<UpdateStatus | null>(null);
  let updateStatusAsked = 0;
  async function refreshUpdateStatus() {
    const ask = ++updateStatusAsked;
    try {
      const latest = await api.updateStatus();
      if (ask === updateStatusAsked) updateStatus = latest ?? null;
    } catch {
      // Not worth a second warning.
    }
  }
  const updateNotices = $derived(
    (updateStatus?.notices ?? []).map(updateNoticeText).filter((t): t is string => t !== null),
  );

  async function installUpdate() {
    installing = true;
    updateError = null;
    try {
      // Restarts the app when done.
      await api.updateInstall();
    } catch (e) {
      updateError = updateErrorText(e);
      installing = false;
    }
  }
  let loadError = $state<string | null>(null);
  let warnings = $state<string[]>([]);
  // C89: the code of a start the owner stopped at the keychain prompt; the box says a plain explanation in place of the raw line.
  let warningFailure = $state<string | null>(null);
  // The clock state comes with the warnings, in one answer (U-22), so the
  // banner and the backend's clock line can never disagree: the line is not
  // in `warnings`, and `clock_off` is true exactly when it was (or the status said so).
  let relayStatus = $state<RelayStatus | null>(null);

  // Back-end problems not about one task (e.g. saving failed). Checked after
  // each task update, since that's when a save happens.
  let warningsAsked = 0;
  async function refreshWarnings() {
    const ask = ++warningsAsked;
    try {
      const latest = await api.warnings();
      // Replies can come back out of order; keep only the newest question's answer.
      if (ask === warningsAsked) {
        warnings = latest.lines;
        warningFailure = latest.failure ?? null;
        relayStatus = { clock_off: latest.clock_off };
      }
    } catch {
      // Not worth a second warning.
    }
  }

  // C60 (#1461): AI billing (`BillingSheet`, its banners) and the spending limit per task (`KeyLimitsSheet`) are put
  // away: kept and tested, but nothing here opens them.
  let showRelayErase = $state(false);
  let showFeedback = $state(false);
  let showRotation = $state(false);
  // This computer's own key change and the old-key notices, for the line in Devices.
  let keyChange = $state<RotationState | null>(null);
  $effect(() => {
    if (showPeers) void refreshKeyChange();
  });
  async function refreshKeyChange() {
    try {
      keyChange = await api.rotationStatus();
    } catch {
      // A failed or busy read leaves what was known: "not finished" must not vanish because one look failed.
    }
  }
  // Devices whose re-issued grant offers more than A last saw: a banner
  // each, until dismissed or sent to after being shown. They inform only.
  const grantNotices = new GrantNotices();
  // Agents that went from a copy of A's conversations to one shared copy (#651): a banner each, until dismissed.
  const agentNotices = new AgentNotices();
  const agentNoticeViews = $derived(noticeViews(agentNotices.list, agents, peers));

  // The agents shared with A change when a grant or card arrives; fetched
  // again on each "agents-updated" event, keeping only the newest reply.
  let agentsAsked = 0;
  // The newest read of each list answered (#1341): only then do the lines
  // about which pairing leads to an agent say anything of "no agent".
  let agentsRead = $state(false);
  let peersRead = $state(false);
  const knownAgents = $derived(agentsRead ? agents : null);
  async function refreshAgents() {
    const ask = ++agentsAsked;
    try {
      const latest = await api.agents();
      if (ask === agentsAsked) {
        agents = latest;
        agentsRead = true;
      }
    } catch {
      // The warnings banner says what's wrong with the connection. No line
      // says "no agent" from a read that failed (#1341).
      if (ask === agentsAsked) agentsRead = false;
    }
  }

  let peersAsked = 0;
  async function refreshPeers() {
    const ask = ++peersAsked;
    try {
      const latest = await api.peers();
      if (ask !== peersAsked) return;
      peers = latest;
      peersRead = true;
      // Unsent drafts don't outlive their time, or a device that says it
      // unpaired this computer. Never because a device or agent is merely
      // missing from a list: lists are empty or short for passing reasons
      // (the backend couldn't start, a read failed, a card is being renewed).
      pruneDrafts();
      clearDraftsOfDevices(unpairedDevices(latest));
    } catch {
      // The warnings banner says what's wrong.
      if (ask === peersAsked) peersRead = false;
    }
  }

  const sorted = $derived([...tasks].sort(inboxOrder));
  const selected = $derived(tasks.find((t) => t.local_id === selectedId) ?? null);
  const needsYou = $derived(tasks.filter((t) => t.status === "needs_answer").length);

  // Updates can arrive out of order: lib/tasks.ts keeps each task's newest
  // fields and, apart from them, its newest actions.
  function upsert(task: TaskView) {
    tasks = upsertTask(tasks, task);
  }

  onMount(() => {
    const unlisten: (() => void)[] = [];
    let closed = false;
    // Asked once; nothing is sent unless the answer is yes.
    void (async () => {
      try {
        const v = await api.vitalsStatus();
        if (!closed && !v.asked) askVitals = true;
      } catch {
        // Not asked this time.
      }
    })();
    // Unsent drafts and the pairing name, from the data directory (AD-10).
    void loadKept().then(() => pruneDrafts());
    (async () => {
      try {
        // Subscribe first and wait for it, then merge the snapshot, so no update is lost or rolled back.
        const offs = await Promise.all([
          api.onTaskUpdated((t) => {
            upsert(t);
            void refreshWarnings();
          }),
          api.onAgentsChanged(() => {
            void refreshAgents();
            void agentNotices.refresh();
          }),
          api.onPeersChanged(() => void refreshPeers()),
          api.onReverifyChanged((views) => {
            reverifiesAsked++;
            reverifies = views;
            // A damaged re-check file is set aside when a request is counted: said in the warnings.
            void refreshWarnings();
          }),
          api.onUpdateAvailable((u) => (update = u)),
          api.onPairLink(() => void takePairLink()),
          api.onOwnLink(() => (ownLinkNote = true)),
          api.onOpenTarget(() => void takeOpenTarget()),
          api.onBackgroundNote((note) => (trayNote = nextNote(trayNote, note))),
          api.onApprovalsUpdated((st) => {
            approvalsEvent = true;
            approvalsSeen++;
            approvals = st;
            void refreshActivity();
          }),
          api.onConnectorActivity(() => void refreshActivity()),
          api.onConnectorPeers(() => void refreshOwnerPeers()),
          // C89: a friend's kind is kept after the pairing, and only a notices event says so: the side list reads again.
          api.onConnectorNotices(() => void refreshOwnerPeers()),
          // Also refetch agents: a fetch that failed while the network was
          // down isn't repeated by an "agents-updated" event.
          api.onStatusChanged(() => {
            void refreshWarnings();
            void refreshUpdateStatus();
            void refreshAgents();
            void grantNotices.refresh();
            void agentNotices.refresh();
          }),
        ]);
        if (closed) return offs.forEach((off) => off());
        unlisten.push(...offs);
        // Agents may wait on the network; they don't hold up the inbox.
        void refreshAgents();
        void refreshPeers();
        void refreshActivity();
        void refreshOwnerPeers();
        void refreshReverifies();
        // A link that launched the app arrived before this window listened.
        void takePairLink();
        // The background check may have announced an update before this
        // window listened; ask once too (nothing without an updater).
        api
          .updateCheck()
          .then((u) => {
            if (u) update = u;
          })
          .catch(() => {})
          // Whatever that check found or refused (it also fires "status-updated", which may have come before the listener).
          .then(() => void refreshUpdateStatus());
        void refreshWarnings();
        void refreshUpdateStatus();
        void grantNotices.refresh();
        void agentNotices.refresh();
        // An event that arrived meanwhile is newer: keep it.
        api
          .approvals()
          .then((st) => {
            if (!approvalsEvent) approvals = st;
          })
          .catch(() => {});
        const [i, snapshot] = await Promise.all([api.appInfo(), api.tasks()]);
        info = i;
        tasks = upsertTasks(tasks, snapshot);
        // Unless a notification click already picked one.
        selectedId ??= sorted[0]?.local_id ?? null;
        // A click that came before this window listened.
        void takeOpenTarget();
      } catch (e) {
        loadError = String(e);
      }
    })();
    return () => {
      closed = true;
      unlisten.forEach((off) => off());
    };
  });

  // C46 (#1447): a refused Open says why under its card (lib/openCardLine.ts), never nothing; the line
  // goes at the next press of Open on that card.
  let openLines = $state<Record<string, string>>({});
  // Per card, the newest press: an answer to an older one says nothing.
  const openPresses: Record<string, number> = {};
  async function openCard(id: string) {
    const press = (openPresses[id] = (openPresses[id] ?? 0) + 1);
    const rest = { ...openLines };
    delete rest[id];
    openLines = rest;
    try {
      await api.cardBoxOpen(id);
    } catch (e) {
      // "Sharing isn't running" is said by what My agent's switch shows: switched off, or on and not working.
      let sharing = null;
      if (needsSharingState(e)) {
        const reading = await api.connectorState().then(sharingState, () => null);
        sharing = { reading, linux: platformOf(navigator.userAgent) === "linux" };
      }
      if (press === openPresses[id]) openLines = { ...openLines, [id]: openCardLine(e, sharing) };
    }
  }
</script>

<div class="app">
  <header class="bar">
    <div class="brand">
      <span class="logo" aria-hidden="true"></span>
      <span class="name">Batonly</span>
      {#if needsYou > 0}
        <span class="pill attention" title="Tasks waiting for your answer">{needsYou} need you</span>
      {/if}
    </div>
    <div class="actions">
      {#if info?.backend === "mock"}
        <span class="pill muted" title="Development backend (BATONLY_BACKEND=mock, debug builds only): these peers and tasks are simulated, nothing goes over the relay">
          Simulated peers
        </span>
      {/if}
      <!-- C49: no always-visible "Approvals" button. A card waiting for the owner opens its own box (C47); the
           approvals view still opens from a notification. -->
      {#if info?.backend === "relay"}
        <button
          class={needsRecheck ? "attention" : ""}
          onclick={() => (showPeers = true)}
          title="Paired devices: safety words, re-checking them, removing them.">
          Devices{needsRecheck ? " (!)" : ""}
        </button>
      {/if}
      <button onclick={() => (showSettings = true)} title="Settings">Settings</button>
    </div>
  </header>

  {#if info?.backend === "relay"}<HermesSavedNotice backend={info?.backend} /><OpenclawSavedNotice /><FriendsNotice /><OwnerNoticeList onCheck={openCheck} browser={browserPeers} />{/if}

  {#if ownLinkNote}
    <p class="update-banner" role="status" data-testid="own-link-note">
      <span>{OWN_LINK_LINE}</span>
      <button onclick={() => (ownLinkNote = false)}>OK</button>
    </p>
  {/if}

  {#if update}
    <p class="update-banner" role="status">
      <span>Batonly {update.version} is available (you have {update.current}).</span>
      <button class="primary" onclick={installUpdate} disabled={installing}>
        {installing ? "Installing…" : "Install and restart"}
      </button>
      {#if updateError}<span class="update-error">{updateError}</span>{/if}
      {#each updateNotices as text (text)}<span class="update-notice" data-testid="update-notice">{text}</span>{/each}
    </p>
  {/if}

  {#each reverifyBanners as v (`${v.device_id}/${v.session}`)}
    {@const b = reverifyBanner(v, wereWordsRendered(v))}
    <p class={b.urgent ? "code-banner" : "update-banner"} role={b.urgent ? "alert" : "status"} data-testid="reverify-banner">
      <span>{b.text}</span>
      <button class={b.urgent ? "primary" : ""} onclick={() => (rechecking = { deviceId: v.device_id, name: v.name })}>
        {b.action}
      </button>
    </p>
  {/each}
  {#each codeChanged as p (`${p.status}/${p.device_id}`)}
    <p class="code-banner" role="alert">
      <span>
        <strong>The safety words of <bdi>{quotedDevice(p.name, "a paired device")}</bdi> changed.</strong> Compare fresh
        words with the other person before using its agents again.
      </span>
      <button class="primary" onclick={() => (showPeers = true)}>Re-check…</button>
    </p>
  {/each}
  {#each unverifiedPeers as p (`${p.status}/${p.device_id}`)}
    <p class="code-banner" role="alert" data-testid="unverified-banner">
      <span>
        <strong><bdi>{quotedDevice(p.name)}</bdi> needs a re-check of safety words.</strong> Tasks from or to it are
        paused until the words match.
      </span>
      <button class="primary" onclick={() => void recheck(p.device_id)}>Re-check…</button>
    </p>
  {/each}
  {#each keyInvalid as p (`${p.status}/${p.device_id}`)}
    <!-- No re-check can help a key that can't be used: Devices offers removing it. -->
    <p class="code-banner" role="alert" data-testid="key-invalid-banner">
      <span>
        <strong><bdi>{quotedDevice(p.name)}</bdi> needs pairing again.</strong> Its key can't be used, so Batonly won't
        send it anything or accept cards from it.
      </span>
      <button class="primary" onclick={() => (showPeers = true)}>Remove…</button>
    </p>
  {/each}
  {#each unpairedBy as p (`${p.status}/${p.device_id}`)}
    <p class="update-banner" role="status">
      <span><bdi>{quotedDevice(p.name)}</bdi> removed this computer. Its open cards were ended.</span>
      <button onclick={() => api.dismissPeerNotice(p.device_id).then(refreshPeers).catch(() => {})}>Dismiss</button>
    </p>
  {/each}
  {#each unpairRefused as p (`${p.status}/${p.device_id}`)}
    <p class="update-banner" role="status">
      <span>
        Couldn't remove <bdi>{quotedDevice(p.name, "a device")}</bdi>. That usually means it already removed this
        computer. If it still lists this computer, remove it there.
      </span>
      <button onclick={() => api.dismissPeerNotice(p.device_id).then(refreshPeers).catch(() => {})}>Dismiss</button>
    </p>
  {/each}

  <GrantNoticeList
    notices={grantNotices.list}
    {agents}
    onDismiss={(id, sinceMs) => void grantNotices.dismiss(id, sinceMs)}
    banner
  />
  <AgentNoticeList
    notices={agentNoticeViews}
    onDismiss={(d, a, c) => void agentNotices.dismiss(d, a, c)}
    banner
  />

  {#if trayNoteText}
    <p class="update-banner" role="status">
      <span>{trayNoteText}</span>
      <button onclick={() => (trayNote = null)}>Dismiss</button>
    </p>
  {/if}

  {#if loadError}
    <p class="error-banner" role="alert">Couldn't load: {loadError}</p>
  {/if}
  <ClockBanner status={relayStatus} />
  {#if warningFailure}
    <div class="failure-slot"><FailureBox failure={failureFor(warningFailure)} titled={false} testid="start-failure" /></div>
  {/if}
  {#each warnings as w, i (i)}
    <p class="error-banner" role="alert">{w}</p>
  {/each}

  {#if openFailed}
    <div class="failure-slot"><FailureBox failure={openFailed} onFix={() => openSharing(openFailedWhat)} testid="sharing-open-failed" /></div>
  {/if}

  <!-- C44 part 3a: the one way in to sharing ("My agent", C46's emptyAgent until C46 builds its page), shown with or
       without a task selected. Read again each time a share screen or Settings closes. -->
  {#if share === null && !showSettings && view !== "box-setup"}
    <MyAgentStart
      platform={platformOf(navigator.userAgent)}
      backend={info?.backend}
      hasCards={!allEmpty(owner) || !!handLine}
      onHandOver={handOver}
      openBoxSetup={() => (view = "box-setup")} />
  {/if}
  <main class="body">
    <SideList {view} {people} onView={(v) => (view = v)} onSettings={() => (showSettings = true)} />
    {#if view === "my-agent"}
      <MyAgentPage
        groups={owner}
        hasPeople={people.length > 0}
        onOpenCard={openCard}
        {openLines}
        onStop={stopCard}
        onOffers={offers}
        handUnreadable={handLine}
        onCheckAgain={checkHandAgain}
        onSignIn={signInAgain}
      />
    {:else if view.startsWith("person:")}
      {@const row = ownerPeers.find((x) => `person:${x.peer}` === view)}
      {#if row}
        {#key row.peer}
          <PersonPage {row} onCheck={(again) => openCheck(row.peer, again)} onChanged={() => void refreshOwnerPeers()} />
        {/key}
      {/if}
    {:else if view === "box-setup"}
      <div class="box-setup-page" data-testid="box-setup-page"><BoxSetup /></div>
    {:else}
      <!-- C53: "Use a friend's agent" is the friend's page in the app; the old Inbox and "New task" are no longer the
           way in. -->
      <FriendsAgent
        onSixWords={(link) => {
          pairLink = { link, seq: ++linkSeq };
          pairing = true;
        }} />
    {/if}
  </main>

  {#if checking}
    {#key checking}
      <CheckBox row={checking.row} again={checking.again} onClose={() => (checking = null)} />
    {/key}
  {/if}

  {#if share === "where"}
    <!-- #1490: a folder set up already (detect says so, or create is refused) goes to its check, never to a new setup. -->
    <ShareWhere onClose={() => (share === "where" ? (share = null) : null)} onChosen={() => openSharing("turn_on")} />
  {:else if share === "devices"}
    <ShareDevices
      onClose={() => (share === "devices" ? (share = null) : null)}
      onOpenPerson={(id) => {
        share = null;
        view = `person:${id}`;
      }} />
  {:else if share === "again"}
    <ShareAgain platform={platformOf(navigator.userAgent) === "windows" ? "windows" : "mac"} onClose={() => (share === "again" ? (share = null) : null)} onPairNew={pairNew} atCheck />
  {:else if share === "on"}
    <ShareAgain
      on
      platform={platformOf(navigator.userAgent) === "windows" ? "windows" : "mac"}
      onClose={() => (share === "on" ? (share = null) : null)}
      onPairNew={pairNew}
      onDevices={() => (share = "devices")}
      onRemove={() => (share = "remove")} />
  {:else if share === "remove"}
    <ShareRemove onClose={() => (share === "remove" ? (share = null) : null)} />
  {/if}

  {#if pairing}
    <PairDialog
      incoming={pairLink}
      onShare={canShareFromHere(navigator.userAgent, info?.backend)
        ? () => {
            pairing = false;
            pairLink = null;
            void openShare();
          }
        : undefined}
      onClose={() => {
        pairing = false;
        pairLink = null;
      }}
    />
  {/if}

  {#if showPeers}
    <PeersDialog
      {peers}
      agents={knownAgents}
      {reverifies}
      {keyChange}
      onRecheck={(p) => void recheck(p.device_id, p.name)}
      onClose={() => {
        showPeers = false;
        void refreshPeers();
      }}
    />
  {/if}

  <!-- After the devices list, so it opens on top of it. -->
  {#if rechecking}
    {#key rechecking.deviceId}
      <ReverifyDialog
        deviceId={rechecking.deviceId}
        name={rechecking.name}
        view={recheckView}
        starting={asking?.deviceId === rechecking.deviceId}
        startError={recheckError}
        onRetry={() => rechecking && void recheck(rechecking.deviceId, rechecking.name, true)}
        onClose={() => {
          rechecking = null;
          recheckError = null;
          // An outcome that was read is dismissed by the dialog; the list follows by event.
          void refreshPeers();
        }}
      />
    {/key}
  {/if}

  {#if askVitals}
    <VitalsConsent onDone={() => (askVitals = false)} />
  {/if}

  {#if showSettings}
    <SettingsDialog
      {info}
      {updateStatus}
      {sharingAsked}
      onClose={() => (showSettings = false)}
      onEraseRelay={() => {
        showSettings = false;
        showRelayErase = true;
      }}
      onRotation={() => {
        showSettings = false;
        showRotation = true;
      }}
      onSeeDevices={canShareFromHere(navigator.userAgent, info?.backend)
        ? () => {
            showSettings = false;
            share = "devices";
          }
        : undefined}
      onRemoveSharing={canShareFromHere(navigator.userAgent, info?.backend)
        ? () => {
            showSettings = false;
            share = "remove";
          }
        : undefined}
      onTurnOn={() => {
        showSettings = false;
        share = "again";
      }}
      linuxSharing={info?.backend === "relay" && platformOf(navigator.userAgent) === "linux"}
      onFeedback={() => {
        showSettings = false;
        showFeedback = true;
      }}
    />
  {/if}

  {#if approving}
    <ApprovalsDialog
      info={approvals}
      note={approvalsNote}
      onClose={() => {
        approving = false;
        approvalsNote = null;
      }}
      onRefresh={() => {
        // A decision was refused because the request changed: read the list now, not at the next look.
        api
          .approvals()
          .then((st) => (approvals = st))
          .catch(() => {});
      }}
      onTurnOn={canShareFromHere(navigator.userAgent, info?.backend)
        ? () =>
            // #1315: the same way on as the main window's button, once this window is gone (the door opens over no
            // dialog). Decided before Approvals closes (#1326 r2): when it can't open now, Approvals stays open with a
            // line saying so; when the door read then finds another window, Approvals comes back with it, unless the
            // person has another window open by then.
            void turnOnFromApprovals({
              canOpen: () => !doorReading && share === null,
              close: async () => {
                approvalsNote = null;
                approving = false;
                await tick();
              },
              open: openShare,
              back: (n) => {
                if (!approving && document.querySelector("dialog[open]") !== null) return;
                approvalsNote = n;
                approving = true;
              },
            })
        : undefined} />
  {/if}

  {#if showFeedback}
    <FeedbackSheet onClose={() => (showFeedback = false)} />
  {/if}

  {#if showRelayErase}
    <RelayEraseSheet onClose={() => (showRelayErase = false)} />
  {/if}

  {#if showRotation}
    <RotationSheet
      onClose={() => {
        showRotation = false;
        void refreshKeyChange();
      }} />
  {/if}
</div>

<style>
  .app {
    display: flex;
    flex-direction: column;
    height: 100vh;
  }
  .bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 10px 16px;
    border-bottom: 1px solid var(--line);
    background: var(--panel);
    -webkit-app-region: drag;
  }
  .bar button,
  .bar .pill {
    -webkit-app-region: no-drag;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .logo {
    width: 22px;
    height: 22px;
    border-radius: 6px;
    background: linear-gradient(135deg, #4338ca, #14b8a6);
    position: relative;
  }
  .logo::after {
    content: "";
    position: absolute;
    left: 5px;
    top: 10px;
    width: 13px;
    height: 3px;
    border-radius: 2px;
    background: white;
    transform: rotate(-45deg);
  }
  .name {
    font-weight: 650;
    letter-spacing: 0.01em;
  }
  .actions {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .body {
    flex: 1;
    display: grid;
    grid-template-columns: minmax(180px, 220px) 1fr;
    min-height: 0;
  }
  .box-setup-page {
    padding: 16px 20px;
    overflow-y: auto;
  }
  .update-banner {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 12px;
    margin: 0;
    padding: 8px 16px;
    background: var(--progress-bg);
    color: var(--progress);
  }
  .update-error {
    color: var(--danger);
  }
  .update-notice {
    flex-basis: 100%;
    font-size: 12px;
  }
  .code-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    margin: 0;
    padding: 10px 16px;
    background: var(--attention-bg);
    color: var(--attention);
    border-bottom: 1px solid var(--attention-line);
  }
  /* C89: the red boxes at the top of the window get the banners' inner margin (Tess, 17 Dec: the text started flush at the edge). */
  .failure-slot {
    padding: 8px 16px;
  }
  .error-banner {
    margin: 0;
    padding: 8px 16px;
    background: var(--danger-bg);
    color: var(--danger);
  }
  button.attention {
    border-color: var(--attention-line);
    background: var(--attention-bg);
    color: var(--attention);
    font-weight: 600;
  }
</style>
