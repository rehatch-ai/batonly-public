<script lang="ts">
  // C52 (#1453): the one sharing switch, in Settings, Sharing and on "My agent": a state line and one button (words
  // and rules in `lib/sharingSwitch.ts`). It reads the state the tray reads (`connector_state`, `sharingState`).
  // Turning off is the same `connector_turn_off` as before, with no question except on Linux, where turning on again
  // is done in a terminal. Turning on is never done here: for a sharing folder that is set up (`canSetUpAgain`: switched
  // off, stopped, or taken off this computer) `onTurnOn` opens today's "Turn sharing on" screen, which keeps its checks
  // and its system question; for one never set up, `openSetup` opens the `sharing` window's "Share your agent", the one
  // place that sets sharing up. Everything shown is our words; nothing from a friend is.
  import { onDestroy, onMount } from "svelte";
  import { api } from "../lib/api";
  import { failureFor, type Failure } from "../lib/failure";
  import { SHARING_STATE_WORDS, SHARING_WATCH, socketNotUpYet, TERMS_SHARING_WORDS as WORDS, canSetUpAgain, hasServiceToStop, installsOnTurnOn, nothingSharing, otherFolder, sharingState } from "../lib/shareFlow";
  import { failureCode } from "../lib/vitals";
  import { shareFlowApi } from "../lib/shareFlowApi";
  import { rereadLater } from "../lib/rereadLater";
  import {
    LINUX_GUIDE_LINK,
    LINUX_OFF_LINE,
    LINUX_OFF_QUESTION as Q,
    NOT_WORKING_LINE,
    OFF_FAILED,
    OFF_FAILED_TAKE_OFF,
    OFF_LINE,
    ON_FAILED,
    ON_STAYS,
    ON_LINE,
    STARTING_LINE,
    ON_TEXT,
    TURN_OFF,
    TURN_ON,
    TURNING_OFF,
  } from "../lib/sharingSwitch";
  import FailureBox from "./FailureBox.svelte";
  import { CHECK_AGAIN } from "../lib/checkWords";
  import { GATEWAY_NOTE, gatewayLine } from "../lib/gatewayLine";
  import LinuxShareGuide from "./LinuxShareGuide.svelte";
  import PutBackLine from "./PutBackLine.svelte";
  import type { StartNotice } from "../lib/ownerCards";
  import PausedBox from "./PausedBox.svelte";

  let {
    startNotice,
    linux = false,
    settings = false,
    takeOffHere = false,
    onTurnOn,
    onChanged,
    read = () => api.connectorState(),
    turnOff = () => api.connectorTurnOff(),
    startError = () => shareFlowApi.startError(),
    openSetup = () => api.sharingOpen("turn_on_ask"),
    openKey = () => api.sharingOpen("ai_key_change"),
  }: {
    /** Linux: turning off asks first, and "off" has no button (a terminal turns it on). */
    linux?: boolean;
    startNotice?: StartNotice;
    /** C44 part 2 (Dee): in Settings, "Sharing is on." says first that it stays on with the window closed. */
    settings?: boolean;
    /** C44 part 2 (Dee): "Take sharing off this computer…" is in the same part, so a failed turn-off names it. */
    takeOffHere?: boolean;
    /** "Turn sharing on" for a set-up folder: today's "Turn sharing on" screen. Without it, "off" has no button. */
    onTurnOn?: () => void;
    /**
     * "Turn sharing on" where sharing was never set up, or where turning on would install the service: the `sharing`
     * window's "Share your agent" with Rust's question already up (C108, `turn_on_ask`).
     */
    openSetup?: () => Promise<void>;
    /** C94: "Add an OpenRouter key.": the `sharing` window's key box. */
    openKey?: () => Promise<void>;
    /** Called once a turn-off has ended (done or not), so the screen around it can look again. */
    onChanged?: () => void;
    read?: typeof api.connectorState;
    turnOff?: () => Promise<unknown>;
    startError?: () => Promise<string | null>;
  } = $props();

  type Shown = "on" | "paused" | "starting" | "off" | "not_working" | "gateway" | "nothing";
  let shown = $state<Shown | null>(null);
  // A service there is to turn off (or one that may be, when the state can't be read).
  let canOff = $state(false);
  // A set-up folder to turn on again (today's screen), not a first setup (the `sharing` window).
  let setUp = $state(false);
  // C108: turning on would install the service (Rust's `installs`): straight to the `sharing` window, as for a setup.
  let installs = $state(false);
  let openFailed = $state<Failure | null>(null);
  let cause = $state<Failure | null>(null);
  // C87: OpenClaw's gateway has not answered for a while; whether the friends' copies are on decides the words.
  let gatewayCopies = $state(false);
  // C61: the cause code sharing is paused for (the box under "Sharing is paused.").
  let pausedCause = $state<string | null>(null);
  let busy = $state(false);
  let said = $state<string | null>(null);
  let failed = $state(false);
  let asking = $state(false);
  let guide = $state(false);
  let question = $state<HTMLDialogElement>();

  // Each look has a number: the connector-state event can start a look while an older one is still reading, and only
  // the newest one may set what is shown (the last event wins). A look that answers after this has gone sets nothing.
  let lookNo = 0;
  let gone = false;

  const FOCUS_EVERY_MS = 2000;
  const LOOK_EVERY_MS = 30_000;
  /** The note of `connector_state` (`COPIES_WAITING_FOR_OPENCLAW` in `connector_service.rs`). */
  const COPIES_WAITING_NOTE = "copies_waiting_for_openclaw";
  // A quiet look that failed (refused while other state reads run, or too slow) is tried again later, so it does not
  // keep an old "off" for good (`lib/rereadLater.ts`).
  // Not while a turn-off runs: its own look ends it.
  const later = rereadLater(() => {
    if (!busy) void look(true);
  });

  // `keep`: an event or focus read; one that fails keeps what is shown and is tried again later (`later`).
  // C106: when a task that runs was first seen with its socket not up yet, in a row of shown reads; it is said as
  // starting for at most the start watch, then as not working (the start may have failed). Only a read that is shown
  // moves it (Randy: an older look whose answer is dropped changes nothing), whichever line that read gives.
  let notUpSince: number | null = null;

  async function look(keep = false) {
    lastLook = Date.now();
    const mine = ++lookNo;
    const current = () => mine === lookNo && !gone;
    try {
      const c = await read();
      const reading = otherFolder(c) ? null : sharingState(c);
      // C106: the socket is not up yet while the task runs, within the start watch since it was first shown so.
      const notUp = socketNotUpYet(c);
      const notUpYet = notUp && (notUpSince === null || Date.now() - notUpSince < SHARING_WATCH.forMs);
      let next: { shown: Shown; cause: Failure | null; copies?: boolean; paused?: string | null };
      // C87: the service runs, but OpenClaw's gateway has not answered for a while (the connector's record, read
      // after its own wait). It is one path for both ways copies and no copies: the words differ, the note is one.
      const gateway = reading === "on" ? (c.notes ?? []).find((n) => n.code === GATEWAY_NOTE) : undefined;
      // C94: the service runs, but its copies for friends wait for OpenClaw (the connector's own record).
      const waiting = reading === "on" && (c.notes ?? []).some((n) => n.code === COPIES_WAITING_NOTE);
      // C94: a service the manager restarts after a refusal reads as "starting", not "stopped": the refusal for a key
      // that is not an OpenRouter key is read then too.
      const refused =
        reading === "on" && !waiting && c.state === "starting" && ((await startError().catch(() => null)) ?? "") === "copies_need_openrouter";
      if (reading === "paused") {
        // C61 (#1462): the lockdown refuses the runtime while it runs: paused, with Dee's cause and step.
        next = { shown: "paused", cause: null, paused: c.state === "running" ? (c.paused ?? null) : null };
      } else if (gateway) {
        next = { shown: "gateway", cause: null, copies: gateway.params?.copies === true };
      } else if (waiting) {
        next = { shown: "not_working", cause: failureFor("sharing_copies_waiting", { fix: "check_again" }) };
      } else if (refused) {
        next = { shown: "not_working", cause: failureFor("copies_need_openrouter") };
      } else if ((reading === "on" && c.state === "starting") || notUpYet) {
        // C106 (#1853): what the tray says; "on" only once the connector runs. A start that fails or a keychain prompt
        // that is denied reads as not running, never on.
        next = { shown: "starting", cause: null };
      } else if (reading === "on" || reading === "off") {
        next = { shown: reading, cause: null };
      } else {
        const why = reading === "not_running" ? ((await startError().catch(() => null)) ?? "sharing_not_running") : null;
        // C94: that cause has its own button ("Add an OpenRouter key."), which the screen does not replace.
        const failure = why
          ? failureFor(why, why === "copies_need_openrouter" || why === "key_store_canceled" ? {} : { fix: "check_again" })
          : failureFor("sharing_cant_tell", { fix: "check_again" });
        next = { shown: "not_working", cause: failure };
      }
      if (!current()) return;
      notUpSince = notUp ? (notUpSince ?? Date.now()) : null;
      later.reset();
      canOff = hasServiceToStop(c);
      setUp = canSetUpAgain(c);
      installs = installsOnTurnOn(c);
      shown = next.shown;
      cause = next.cause;
      gatewayCopies = next.copies === true;
      pausedCause = next.paused ?? null;
    } catch (e) {
      if (!current()) return;
      const code = typeof e === "object" && e !== null && "code" in e ? e.code : null;
      if (keep && shown !== null && code !== "no_connector") {
        later.failed();
        return;
      }
      // No connector to ask (simulated peers): nothing to say, as in the tray.
      if (typeof code !== "string" || code === "no_connector") {
        shown = "nothing";
        return;
      }
      canOff = true;
      shown = "not_working";
      cause = failureFor("sharing_cant_tell", { fix: "check_again" });
    }
  }

  let changingPause = $state(false);
  let pauseError = $state<string | null>(null);
  async function changePause(notice?: StartNotice) {
    if (busy || changingPause) return;
    changingPause = true;
    pauseError = null;
    try {
      if (notice) {
        await api.connectorPause();
        notice.dismiss();
      } else {
        await api.connectorResume();
      }
    } catch (e) {
      if (failureCode(e) !== "not_confirmed") {
        pauseError = notice ? "Batonly couldn’t confirm the pause. Check the sharing switch." : "Batonly couldn’t confirm that sharing resumed.";
      }
    } finally {
      // The connector's state event also triggers a read when it arrives.
      await look();
      changingPause = false;
    }
  }

  async function turnOn() {
    openFailed = null;
    if (setUp && !installs) {
      onTurnOn?.();
      return;
    }
    try {
      await openSetup();
    } catch (e) {
      openFailed = failureFor(failureCode(e), { fix: "try_again" });
    }
  }

  // C94: "Add an OpenRouter key.": the key box. The line goes by itself once a key is saved and sharing starts.
  function addKey() {
    void openKey().catch(() => {});
  }

  // "Check again": what the last turn-off said is old news then.
  function checkAgain() {
    said = null;
    failed = false;
    void look();
  }

  function askOff() {
    if (busy) return;
    if (!linux) {
      void off();
      return;
    }
    asking = true;
    guide = false;
    queueMicrotask(() => question?.showModal());
  }

  async function off() {
    if (busy) return;
    question?.close();
    busy = true;
    said = null;
    failed = false;
    try {
      await turnOff();
      // Look again before saying it: a connector started by hand serves on.
      try {
        const now = await read();
        if (now.state === "refused") said = WORDS.unchecked;
        else if (!nothingSharing(now)) said = WORDS.stillOn;
      } catch {
        said = WORDS.unchecked;
      }
    } catch {
      failed = true;
    } finally {
      await look();
      busy = false;
      onChanged?.();
    }
  }

  // The connector's state changed (sharing turned on in the `sharing` window, stopped, started): read again, with no press.
  let unlisten: (() => void) | null = null;
  let timer: ReturnType<typeof setInterval> | null = null;
  // The window comes back from the tray (closing only hides it): read again, in case no event reached it.
  let lastLook = 0;
  const onFocus = () => {
    if (Date.now() - lastLook < FOCUS_EVERY_MS) return;
    later.reset();
    void look(true);
  };
  onMount(() => {
    void look();
    window.addEventListener("focus", onFocus);
    // C94: the copies' wait ends (and a key is saved) with nothing done here: read again now and then.
    timer = setInterval(() => void look(true), LOOK_EVERY_MS);
    Promise.resolve()
      .then(() =>
        api.onConnectorState(() => {
          later.reset();
          void look(true);
        }),
      )
      .then((f) => {
        if (gone) f();
        else unlisten = f;
      })
      .catch(() => {});
  });
  onDestroy(() => {
    gone = true;
    later.stop();
    window.removeEventListener("focus", onFocus);
    if (timer) clearInterval(timer);
    unlisten?.();
    unlisten = null;
  });
</script>

{#if pauseError}<p role="alert">{pauseError}</p>{/if}
{#if shown === "on"}
  <div class="switch" data-testid="sharing-switch">
    <p data-testid="sharing-switch-line">{ON_LINE}</p>
    {#if startNotice}
      {@const notice = startNotice}
      <div class="start-notice" data-testid="start-notice">
        <p role="status">A friend’s card didn’t start because Batonly couldn’t check that your agent was safe to share.</p>
        <p>Pausing stops all current cards. If you keep sharing on, Batonly will check later cards as usual. It won’t retry this one.</p>
        <div class="row">
          <button type="button" disabled={busy || changingPause} onclick={() => void changePause(notice)}>Pause sharing</button>
          <button type="button" disabled={busy || changingPause} onclick={() => notice.dismiss()}>Keep sharing on</button>
          <button type="button" onclick={() => notice.report()}>Report</button>
        </div>
      </div>
    {/if}
    <p class="muted" data-testid="sharing-switch-text">{settings ? `${ON_STAYS} ${ON_TEXT}` : ON_TEXT}</p>
    {#if canOff}
      <div class="row">
        <button type="button" disabled={busy || changingPause} onclick={askOff} data-testid="sharing-switch-off">{busy ? TURNING_OFF : TURN_OFF}</button>
      </div>
    {/if}
  </div>
{:else if shown === "paused"}
  <div class="switch" data-testid="sharing-switch">
    <p data-testid="sharing-switch-line">{SHARING_STATE_WORDS.paused}</p>
    <PausedBox cause={pausedCause} />
    {#if pausedCause === "owner_paused"}
      <button type="button" disabled={busy || changingPause} onclick={() => void changePause()}>Resume sharing</button>
    {/if}
    {#if canOff}
      <div class="row">
        <button type="button" disabled={busy || changingPause} onclick={askOff} data-testid="sharing-switch-off">{busy ? TURNING_OFF : TURN_OFF}</button>
      </div>
    {/if}
  </div>
{:else if shown === "starting"}
  <div class="switch" data-testid="sharing-switch">
    <p data-testid="sharing-switch-line">{STARTING_LINE}</p>
    {#if canOff}
      <div class="row">
        <button type="button" class="quiet" disabled={busy} onclick={askOff} data-testid="sharing-switch-off">{busy ? TURNING_OFF : TURN_OFF}</button>
      </div>
    {/if}
  </div>
{:else if shown === "off"}
  <div class="switch" data-testid="sharing-switch">
    {#if linux}
      <p data-testid="sharing-switch-line">
        {LINUX_OFF_LINE}
        <button type="button" class="link" onclick={() => (guide = !guide)} data-testid="sharing-switch-guide">{LINUX_GUIDE_LINK}</button>
      </p>
    {:else}
      <p data-testid="sharing-switch-line">{OFF_LINE}</p>
      {#if onTurnOn}
        <div class="row">
          <button type="button" class="primary" onclick={() => void turnOn()} data-testid="sharing-switch-on">{TURN_ON}</button>
        </div>
        <!-- Dee (row 7): the box with the cause's words and "Try again"; her fixed line only where it has none, not beside it. -->
        {#if openFailed?.unknown}<p class="error" role="alert" data-testid="sharing-switch-on-failed">{ON_FAILED}</p>
        {:else if openFailed}<FailureBox failure={openFailed} onFix={() => void turnOn()} testid="sharing-switch-open-failed" />{/if}
      {/if}
    {/if}
    <!-- C61: a failed put-back of the owner's OpenClaw settings, said while sharing is off. -->
    <PutBackLine />
  </div>
{:else if shown === "gateway"}
  <!-- C87 (Dee, 17 Dec): in place of "Sharing is on": one line, one button, and it goes back by itself. -->
  <div class="switch" data-testid="sharing-switch">
    <p data-testid="sharing-switch-gateway">{gatewayLine(gatewayCopies)}</p>
    <div class="row">
      <button type="button" disabled={busy} onclick={checkAgain} data-testid="sharing-switch-gateway-check">{CHECK_AGAIN}</button>
      {#if canOff}
        <button type="button" class="quiet" disabled={busy} onclick={askOff} data-testid="sharing-switch-off">{busy ? TURNING_OFF : TURN_OFF}</button>
      {/if}
    </div>
  </div>
{:else if shown === "not_working" && cause}
  <div class="switch" data-testid="sharing-switch">
    <p data-testid="sharing-switch-line">{NOT_WORKING_LINE}</p>
    <FailureBox failure={cause} titled={false} {busy} onFix={cause.fix.action === "add_openrouter_key" ? addKey : cause.fix.action === "turn_on" ? () => void turnOn() : checkAgain} testid="sharing-switch-cause" />
    {#if canOff}
      <div class="row">
        <button type="button" class="quiet" disabled={busy} onclick={askOff} data-testid="sharing-switch-off">{busy ? TURNING_OFF : TURN_OFF}</button>
      </div>
    {/if}
  </div>
{/if}
{#if said}<p role="status" data-testid="sharing-switch-said">{said}</p>{/if}
{#if failed}<p class="error" role="alert" data-testid="sharing-switch-failed">{takeOffHere ? OFF_FAILED_TAKE_OFF : OFF_FAILED}</p>{/if}
{#if guide && !asking}<LinuxShareGuide />{/if}

{#if asking}
  <dialog
    bind:this={question}
    aria-labelledby="sharing-off-title"
    onclose={() => {
      asking = false;
      guide = false;
    }}
    data-testid="sharing-switch-question">
    <div class="body">
      <h2 id="sharing-off-title">{Q.title}</h2>
      <p data-testid="sharing-switch-question-text">
        {Q.before}<button type="button" class="link" onclick={() => (guide = !guide)} data-testid="sharing-switch-question-guide">{Q.link}</button>{Q.after}
      </p>
      {#if guide}<LinuxShareGuide />{/if}
      <div class="row-end">
        <button type="button" class="danger" onclick={() => void off()} data-testid="sharing-switch-question-yes">{Q.yes}</button>
        <!-- The safe button is the one the keyboard starts on. -->
        <!-- svelte-ignore a11y_autofocus -->
        <button type="button" autofocus onclick={() => question?.close()} data-testid="sharing-switch-question-no">{Q.no}</button>
      </div>
    </div>
  </dialog>
{/if}

<style>
  .switch {
    display: grid;
    gap: 8px;
  }
  .start-notice {
    display: grid;
    gap: 8px;
    padding: 10px 12px;
    background: var(--attention-bg);
    border: 1px solid var(--attention-line);
    border-radius: 6px;
  }
  .switch p {
    margin: 0;
  }
  .row,
  .row-end {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }
  .row-end {
    justify-content: flex-end;
  }
  .muted {
    color: var(--muted);
    font-size: 13px;
  }
  .error {
    color: var(--danger);
  }
  .link,
  .quiet {
    background: none;
    border: none;
    padding: 0;
    color: inherit;
    text-decoration: underline;
    cursor: pointer;
    font: inherit;
  }
  .quiet {
    color: var(--muted);
    font-size: 13px;
  }
  dialog {
    width: min(480px, 90vw);
    padding: 0;
    border: 1px solid var(--line);
    border-radius: 14px;
    background: var(--bg);
    color: var(--text);
  }
  dialog .body {
    display: grid;
    gap: 12px;
    padding: 20px 22px;
  }
  dialog h2 {
    margin: 0;
    font-size: 18px;
  }
</style>
