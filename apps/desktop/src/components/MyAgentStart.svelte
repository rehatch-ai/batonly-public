<script lang="ts">
  // C44 part 3a (#1445): "My agent" while nobody has access yet, the main window's one way in to sharing (C46's
  // `emptyAgent`; until C46 it is a strip above the main window's list and task, read again whenever a share screen
  // or Settings closes). It finds and checks the agent here
  // and only reads (N10): the offer screen opens in the `sharing` window, by itself only the first time
  // (`sharing_open_first`). An agent found and not shared yet opens the `sharing` window on "Share your agent" (C44
  // part 3b), the only place that sets sharing up and installs it; sharing that is off opens today's "Turn sharing
  // on" screen, which goes to that window when turning on would install. Only our words: every failure is C50's one
  // screen.
  import { onDestroy, onMount } from "svelte";
  import { api } from "../lib/api";
  import { failureFor, type Failure } from "../lib/failure";
  import { failureCode } from "../lib/vitals";
  import { pairedNames, type SharePlatform } from "../lib/shareFlow";
  import { shareFlowApi } from "../lib/shareFlowApi";
  import { shareSetupApi } from "../lib/shareSetupApi";
  import { rereadLater } from "../lib/rereadLater";
  import { BOX_SHARING_PAUSED, BOX_PAUSE_MESSAGE, CONTINUE as BOX_SETUP_CONTINUE, TITLE as BOX_SETUP_TITLE } from "../lib/boxSetup";
  import {
    CHECK_AGAIN,
    LOOKING,
    LOOKING_AFTER_MS,
    NO_AGENT_LINE,
    NO_AGENT_TEXT,
    NO_AGENT_TITLE,
    NO_CARDS,
    OFFERS,
    SHOW_WHERE,
    notSetUpText,
    notSetUpTitle,
    readMyAgent,
    type MyAgentReads,
    type MyAgentState,
  } from "../lib/myAgent";
  import FailureBox from "./FailureBox.svelte";
  import SharingSwitch from "./SharingSwitch.svelte";

  let {
    platform,
    backend,
    onHandOver,
    openBoxSetup = () => {},
    hasCards = false,
    reads = {
      running: shareFlowApi.showsSharing,
      setUpOff: shareFlowApi.canSetUpAgain,
      boxReady: () => api.boxSetupRecord().then((r) => r?.complete === true),
      boxNeedsFinish: () => api.boxSetupRecord().then((r) => r?.needs_finish === true),
      detect: shareSetupApi.detect,
    },
    anybody = async () => {
      const p = pairedNames(await api.connectorPeers());
      // Rows the connector could not read, or left out, are somebody too.
      return p === null || p.count > 0 || p.others;
    },
    openFirst = (nobody: boolean) => api.sharingOpenFirst(nobody),
    openOffers = () => api.sharingOpen("offer"),
    openTurnOn = () => api.sharingOpen("turn_on"),
    openTurnOnAsk = () => api.sharingOpen("turn_on_ask"),
  }: {
    platform: SharePlatform;
    backend: string | undefined;
    /**
     * The folder choice for "Show Batonly where it is" (`where`) and today's "Turn sharing on" (`again`). With sharing
     * running, "What can friends ask for?" opens the `sharing` window on the offer screen (C44 part 2, Dee's rule).
     */
    onHandOver: (to: "where" | "again") => void;
    /** Opens the main window's box setup screen to finish a legacy setup record. */
    openBoxSetup?: () => void;
    /** A card is in any of the three groups (C89): the "No cards right now" line goes. */
    hasCards?: boolean;
    reads?: MyAgentReads;
    /** Whether anybody has access. Unreadable counts as yes: the window then never opens by itself. */
    anybody?: () => Promise<boolean>;
    openFirst?: (nobody: boolean) => Promise<boolean>;
    openOffers?: () => Promise<void>;
    /** C44 part 3b: the `sharing` window on "Share your agent" ("What can friends ask for?": its button is pressed there). */
    openTurnOn?: () => Promise<void>;
    /** C108: the same, for "Turn sharing on": Rust's question is already up there. */
    openTurnOnAsk?: () => Promise<void>;
  } = $props();

  const linux = $derived(backend === "relay" && platform === "linux");
  const shown = $derived(backend === "relay" && (platform === "mac" || platform === "windows"));

  let now = $state<MyAgentState | null>(null);
  let slow = $state(false);
  let reading = false;
  let openFailed = $state<Failure | null>(null);
  // Asked once a run of this page: the flag in Rust decides the rest.
  let firstAsked = false;
  // A read that answers after this page has gone (a share screen or Settings opened) changes nothing and asks nothing.
  let gone = false;
  // The connector-state event came while a read was still going: read once more when it ends (the last event wins).
  let again = false;
  let unlisten: (() => void) | null = null;
  onDestroy(() => {
    gone = true;
    later.stop();
    window.removeEventListener("focus", onFocus);
    unlisten?.();
    unlisten = null;
  });

  // `quiet`: after the switch turned sharing off, read again in place, so the switch (and what it said) stays.
  async function look(quiet = false) {
    if (reading) return;
    reading = true;
    lastLook = Date.now();
    if (!quiet) now = null;
    slow = false;
    openFailed = null;
    const timer = setTimeout(() => (slow = true), LOOKING_AFTER_MS);
    let read: MyAgentState;
    try {
      read = await readMyAgent(reads);
    } finally {
      clearTimeout(timer);
      slow = false;
      reading = false;
    }
    if (gone) return;
    if (read.at !== "failed") later.reset();
    now = read;
    // An event came during this read: only the connector's state is read again (no detection).
    if (again) {
      again = false;
      void refresh();
    }
    if (read.at === "ready" && !firstAsked) {
      firstAsked = true;
      try {
        const nobody = !(await anybody());
        if (!gone) await openFirst(nobody);
      } catch {
        // The press below still opens it.
      }
    }
  }

  // Sharing was turned on, stopped or started (also in the `sharing` window), or the window came back from the tray
  // (closing only hides it): read the connector's state again, in place, with no press. Only that cheap read: the
  // detection (`reads.detect`) is one at a time in Rust (`share_detect_busy`) and the `sharing` window runs it too, so
  // it runs on the first look and on a press only. A read that fails or can't tell keeps what is shown; a state read
  // that failed is tried again later (`later`, never the detection).
  async function refresh() {
    if (!looked || gone) return;
    if (reading) {
      again = true;
      return;
    }
    reading = true;
    lastLook = Date.now();
    let next: MyAgentState | null = null;
    let failed = false;
    try {
      if (await reads.running()) next = { at: "ready" };
      else if (await reads.setUpOff()) next = { at: "off" };
      else if (now?.at === "ready" || now?.at === "off") {
        // Sharing was on or off and now is neither (taken off this computer): the one case that needs the detection.
        const r = await readMyAgent(reads);
        if (r.at !== "failed") next = r;
      }
    } catch {
      // Keep what is shown, and read again a little later (`lib/rereadLater.ts`).
      failed = true;
    } finally {
      reading = false;
    }
    if (gone) return;
    if (failed) later.failed();
    else later.reset();
    if (next && (next.at !== now?.at || (next.at !== "ready" && next.at !== "off"))) now = next;
    if (again) {
      again = false;
      void refresh();
    }
  }
  const stateChanged = () => {
    later.reset();
    void refresh();
  };
  // A quiet read that failed (refused while other state reads run, or too slow) is tried again later, so it does not
  // keep an old "off" for good.
  const later = rereadLater(() => void refresh());
  // The window comes back from the tray: read again, in case no event reached it (at most once in 2 s).
  let lastLook = 0;
  const onFocus = () => {
    if (Date.now() - lastLook < 2000) return;
    later.reset();
    void refresh();
  };
  onMount(() => {
    window.addEventListener("focus", onFocus);
    Promise.resolve()
      .then(() => api.onConnectorState(stateChanged))
      .then((f) => {
        if (gone) f();
        else unlisten = f;
      })
      .catch(() => {});
  });

  async function offers(open: () => Promise<void> = openOffers) {
    openFailed = null;
    try {
      await open();
    } catch (e) {
      openFailed = failureFor(failureCode(e), { fix: "try_again" });
      retry = open;
    }
  }
  // What the failure's "Try again" opens again.
  let retry: () => Promise<void> = () => openOffers();

  // Once there is something to show: the app's backend is read after this page is drawn.
  let looked = false;
  $effect(() => {
    if (shown && !looked) {
      looked = true;
      void look();
    }
  });
</script>

{#if linux}
  <!-- C52: the one switch, Linux's: turning off asks first; while off, a terminal turns it on (the guide). -->
  <section class="my-agent" data-testid="my-agent">
    <SharingSwitch linux />
  </section>
{:else if shown}
  <section class="my-agent" data-testid="my-agent">
    {#if now === null}
      {#if slow}<p class="muted" role="status" data-testid="my-agent-looking">{LOOKING}</p>{/if}
    {:else if BOX_SHARING_PAUSED && (now.at === "box" || now.at === "box_finish")}
      <p data-testid="my-agent-hint">{BOX_PAUSE_MESSAGE}</p>
    {:else if now.at === "ready" || now.at === "new" || now.at === "box"}
      <!-- C52: the one switch, where sharing runs (or can't be told); a turn-off reads this page again. -->
      {#if now.at === "ready"}<SharingSwitch onTurnOn={() => onHandOver("again")} openSetup={openTurnOnAsk} onChanged={() => void look(true)} />{/if}
      {#if !hasCards}<p data-testid="my-agent-no-cards">{NO_CARDS}</p>{/if}
      <button
        class="primary"
        onclick={() => void (now?.at !== "ready" ? offers(openTurnOn) : offers())}
        data-testid="my-agent-offers">{OFFERS}</button>
      {#if openFailed}<FailureBox failure={openFailed} onFix={() => void offers(retry)} testid="my-agent-open-failed" />{/if}
    {:else if now.at === "box_finish"}
      <h2 data-testid="my-agent-title">{BOX_SETUP_TITLE}</h2>
      <button class="primary" onclick={() => openBoxSetup()} data-testid="my-agent-box-setup">{BOX_SETUP_CONTINUE}</button>
    {:else if now.at === "off"}
      <!-- C52: the one switch: "Sharing is off. …" and "Turn sharing on" (today's "Turn sharing on" screen). -->
      <div data-testid="my-agent-off"><SharingSwitch onTurnOn={() => onHandOver("again")} openSetup={openTurnOnAsk} onChanged={() => void look(true)} /></div>
    {:else if now.at === "unsupported"}
      <h2 data-testid="my-agent-title">{now.title}</h2>
      <p data-testid="my-agent-text">{now.text}</p>
      <button class="primary" onclick={() => void look()} data-testid="my-agent-check">{CHECK_AGAIN}</button>
    {:else if now.at === "not_set_up"}
      <h2 data-testid="my-agent-title">{notSetUpTitle(now.runtime)}</h2>
      <p data-testid="my-agent-text">{notSetUpText(now.runtime)}</p>
      <button class="primary" onclick={() => void look()} data-testid="my-agent-check">{CHECK_AGAIN}</button>
    {:else if now.at === "none"}
      <h2 data-testid="my-agent-title">{NO_AGENT_TITLE}</h2>
      <p data-testid="my-agent-text">{NO_AGENT_TEXT}</p>
      <p class="muted" data-testid="my-agent-hint">{NO_AGENT_LINE}</p>
      <button class="primary" onclick={() => void look()} data-testid="my-agent-check">{CHECK_AGAIN}</button>
      <p><button class="link" onclick={() => onHandOver("where")} data-testid="my-agent-show-where">{SHOW_WHERE}</button></p>
    {:else}
      <FailureBox failure={now.failure} onFix={() => void look()} testid="my-agent-failed" />
    {/if}
  </section>
{/if}

<style>
  .my-agent {
    padding: 12px 16px;
    border-bottom: 1px solid var(--border, #e5e7eb);
  }
  .muted {
    color: var(--muted, #6b7280);
  }
  .link {
    background: none;
    border: none;
    padding: 0;
    color: inherit;
    text-decoration: underline;
    cursor: pointer;
  }
</style>
