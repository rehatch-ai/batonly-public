<script lang="ts">
  // C44 part 3b (#1445): "Share your agent", the `sharing` window's first screen while sharing is not set up or not
  // installed. Nothing is asked when it opens. Its one button calls `sharing_turn_on`, which asks Rust's system
  // question ("Turn sharing on?") before anything is set up or installed; Cancel leaves this screen as it was. While
  // sharing starts (Hermes can take two minutes) it says the main window's waiting line, and reads the offer screen
  // until the connector answers; then the offer screen. For OpenClaw, Rust stops before the install for a subscription
  // sign-in not yet answered (G21, Sam's choice B): the subscription warning, whose Continue presses again (a second
  // question). Only our words.
  // C44 part 2b (#1445, Steerer's ruling B): with both programs found and sharing never set up (`sharing_programs`),
  // Dee's grey line under the button names the program it sets up, with a link to the other; a press on the link
  // changes only that line (and clears a failure the last press left), asks nothing, and the button then passes the
  // program the line names. Rust checks it again against a fresh detection; not ready, it is said with the program's
  // own failure (`share_nothing_ready.<program>`), the line still there to choose back.
  // C108 (#1869): opened by "Turn sharing on" in the main window or the tray (`askAtOnce`, Rust's `askNow`, given once),
  // the screen presses its own button once by itself, so Rust's question is up with no second press. Rust picks the
  // question's text; this page sends nothing about it. "Turn on" in that question stays the only yes; Cancel leaves
  // this screen with its button, as after a press.
  import { onDestroy, onMount, tick } from "svelte";
  import { api, type OfferView } from "../lib/api";
  import { failureFor, needsFixingFailure, startErrorCode, startFailure, type Failure } from "../lib/failure";
  import { TURN_ON } from "../lib/myAgent";
  import { BACKGROUND_LINE } from "../lib/offer";
  import { OWN_NOT_SAVED, OWN_USE_KEY_BACK } from "../lib/ownDevices";
  import { boundedRead, ON_RECHECK_MS, SHARING_WATCH, STARTING_WATCH_LINE, watchUntil, type WatchTimes } from "../lib/shareFlow";
  import { failReasons, type CheckLine } from "../lib/shareSetup";
  import { removableSettings } from "../lib/checkWords";
  import {
    KEEPS_PROGRAM_LINE,
    LEFT_AS_IT_WAS,
    PROGRAM_LINE,
    PROGRAM_LINK,
    removeOfferLine,
    SHOW_SETTINGS,
    SHARE_START_TEXT,
    SHARE_START_TITLE,
    turnOnFailureCode,
    unsupportedTurnOnFailure,
    type Program,
    type Programs,
    type TurnedOn,
  } from "../lib/shareStart";
  import { failureCode } from "../lib/vitals";
  import FailureBox from "./FailureBox.svelte";
  import SubscriptionWarning from "./SubscriptionWarning.svelte";

  let {
    onOn,
    askAtOnce = false,
    turnOn = (own: boolean, program?: Program) => (program === undefined ? api.sharingTurnOn(own) : api.sharingTurnOn(own, program)),
    programs = () => api.sharingPrograms(),
    showCheck = () => api.sharingShowCheck(),
    showBoxSetup = () => api.sharingShowBoxSetup(),
    read = () => api.offerView(),
    times = SHARING_WATCH,
    recheckMs = ON_RECHECK_MS,
    wasFronted = async () => (await api.sharingView()).fronted === true,
    startError = async () => startErrorCode(await api.sharingStartError()),
  }: {
    /** Sharing runs: the window shows the offer screen. */
    onOn: () => void;
    /** C108: press the button once, by itself, when the screen opens. */
    askAtOnce?: boolean;
    /** `own`: this press is the subscription warning's Continue. */
    /** `program`: the one the grey line names, only while the line shows. */
    turnOn?: (own: boolean, program?: Program) => Promise<TurnedOn>;
    /** C44 part 2b: both programs found and nothing set up yet, else null. */
    programs?: () => Promise<Programs>;
    /** Item 895: "Show these settings" opens main on "Is everything ready?". */
    showCheck?: () => Promise<void>;
    /** Legacy box setup record: "Continue" opens main on the box setup screen. */
    showBoxSetup?: () => Promise<void>;
    /** The offer screen's read: it answers once the connector runs. */
    read?: () => Promise<OfferView>;
    times?: WatchTimes;
    /** C106: after the wait ran out, how often the screen still reads (`ON_RECHECK_MS`). */
    recheckMs?: number;
    /** C108: Rust's word that the window was only brought to the front since the last read. */
    wasFronted?: () => Promise<boolean>;
    /** C106 (Tess, Mac, 17 Dec): the connector's reason for not starting, as a code (`key_store_canceled`: the keychain prompt was denied). */
    startError?: () => Promise<string | null>;
  } = $props();

  let busy = $state(false);
  let starting = $state(false);
  let failure = $state<Failure | null>(null);
  // Item 895: the failure is the doctor refusing OpenClaw's own leftover settings: "Show these settings" comes first.
  let refused = $state(false);
  // A0b (#68): the failure names a runtime version Batonly does not support; the "Turn sharing on first..." line is hidden.
  let versionNotice = $state(false);
  // What the failure's button does: press "Turn sharing on" again, or watch again.
  let again = $state<"turn_on" | "watch">("turn_on");
  // G21: the subscription warning's providers while it shows.
  let own = $state<string[] | null>(null);
  let keyBack = $state(false);
  let notSaved = $state(false);
  let stop: (() => void) | null = null;
  let gone = false;
  // C106 (#1853; Tess, Windows, 17 Dec): the failure said when the wait ran out, while the screen still reads after it.
  let waitedOut: Failure | null = null;
  let later: ReturnType<typeof setTimeout> | null = null;
  // C106 (Tess, Mac, 17 Dec): the owner denied the keychain prompt, so the connector stopped for good until sharing is
  // turned on again: the screen says so in Dee's words and stops waiting, never "Sharing is taking a while".
  const DENIED = "key_store_canceled";
  let denied = false;
  async function startDenied(): Promise<boolean> {
    try {
      return (await boundedRead(() => startError(), recheckMs)) === DENIED;
    } catch {
      return false;
    }
  }
  function showDenied() {
    stop = null;
    starting = false;
    again = "turn_on";
    versionNotice = false;
    failure = failureFor(DENIED);
    waitedOut = null;
    if (later) clearTimeout(later);
    later = null;
  }
  onDestroy(() => {
    gone = true;
    if (later) clearTimeout(later);
    stop?.();
  });

  // C44 part 2b: the line, once Rust has answered; none until then, and none on any failure to read it.
  let line = $state<{ shares: Program; other: Program } | null>(null);
  const isProgram = (p: unknown): p is Program => p === "openclaw" || p === "hermes";
  // A press waits for this read: both start the programs' version checks, one at a time in Rust.
  function readPrograms(): Promise<void> {
    line = null;
    return Promise.resolve()
      .then(() => programs())
      .then((p) => {
        if (!gone && p && isProgram(p.shares) && isProgram(p.other) && p.shares !== p.other) {
          line = { shares: p.shares, other: p.other };
        }
      })
      .catch(() => {});
  }
  let found: Promise<void> = readPrograms();

  // C108: one press by itself, only on this screen's first showing after an asking open.
  // C108 (Tess, Mac; Randy): a "Turn sharing on" press while this window is open only brings it to the front (no ask).
  // A failure it still shows may be old (the owner fixed it meanwhile in the main window), so when Rust says the window
  // was brought to the front (`sharing_view`'s `fronted`, minted and cleared in Rust), the screen drops it and presses
  // its own button again, so that press still turns sharing on with one press from the main window. A plain focus
  // (Cmd-Tab, the return from a system question) changes nothing and presses nothing.
  const fronted = async () => {
    if (gone) return;
    // Read on every focus, so Rust's mark is taken by the focus it was set for and never waits for a later one
    // (Randy): a mark set while nothing was shown is used up here, doing nothing.
    let yes = false;
    try {
      yes = await wasFronted();
    } catch {
      return;
    }
    // The denied keychain prompt's words stay: the window is fronted again when that system question closes.
    if (!yes || gone || busy || starting || own !== null || failure === null || failure.code === DENIED) return;
    failure = null;
    refused = false;
    versionNotice = false;
    again = "turn_on";
    void press();
  };
  onMount(() => {
    if (askAtOnce) void press();
    const onFocus = () => void fronted();
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  });

  async function other() {
    if (!line || busy || starting) return;
    line = { shares: line.other, other: line.shares };
    failure = null;
    refused = false;
    versionNotice = false;
    // The failure's branch gives way to the button's: keep the keyboard on the link.
    await tick();
    document.querySelector<HTMLElement>('[data-testid="share-start-other"]')?.focus();
  }

  function watch() {
    stop?.();
    failure = null;
    starting = true;
    stop = watchUntil(
      async () => {
        try {
          await read();
          return true;
        } catch (e) {
          // Not answering yet: if the connector said why it stopped (a denied keychain prompt), stop waiting.
          if (await startDenied()) {
            denied = true;
            return true;
          }
          throw e;
        }
      },
      (why) => {
        stop = null;
        if (gone) return;
        starting = false;
        if (denied) {
          denied = false;
          showDenied();
        } else if (why === "settled") {
          onOn();
        } else {
          again = "watch";
          failure = startFailure(null);
          waitedOut = failure;
          keepReading();
          // The wait ran out: if the connector had said why it stopped, say that instead.
          void startDenied().then((d) => {
            if (d && !gone && failure === waitedOut) showDenied();
          });
        }
      },
      times,
    );
  }

  // C106: after the wait ran out, the screen does not stay on "Sharing is taking a while": it reads now and then while
  // it shows that, and a read that answers (the connector is up) goes on as a settled wait does. "Check again", a press
  // or the screen's end stops it.
  function keepReading() {
    if (later) clearTimeout(later);
    later = setTimeout(async () => {
      later = null;
      const still = () => !gone && !starting && failure !== null && failure === waitedOut;
      if (!still()) return;
      try {
        // Each read bounded, as ShareAgain's re-read is: a hung read is a failed one, and the next is set.
        await boundedRead(() => read(), recheckMs);
      } catch {
        if (!still()) return;
        if (await startDenied()) {
          if (still()) showDenied();
          return;
        }
        if (still()) keepReading();
        return;
      }
      if (!still()) return;
      failure = null;
      waitedOut = null;
      onOn();
    }, recheckMs);
  }

  async function press(confirmOwn = false) {
    if (busy || starting) return;
    busy = true;
    failure = null;
    refused = false;
    versionNotice = false;
    keyBack = false;
    let r: TurnedOn;
    try {
      await found;
      if (gone) return;
      r = line ? await turnOn(confirmOwn, line.shares) : await turnOn(confirmOwn);
    } catch (e) {
      if (gone) return;
      const code = failureCode(e);
      if (!KEEPS_PROGRAM_LINE.includes(code)) found = readPrograms();
      // Cancel (or any other end of the question that is not a yes) changes nothing on the screen.
      if (!LEFT_AS_IT_WAS.includes(code)) {
        own = null;
        again = "turn_on";
        const unsupported = unsupportedTurnOnFailure(e, code);
        versionNotice = unsupported !== null;
        if (unsupported) {
          failure = unsupported;
        } else {
          const said = turnOnFailureCode(e, code);
          // Its own fix ("Check again") where it has words; else "Try again". Either presses "Turn sharing on" again.
          const words = failureFor(said);
          failure = words.unknown && words.title === failureFor(null).title ? failureFor(said, { fix: "try_again" }) : words;
        }
      } else if (confirmOwn) {
        // Cancel on the second question: back to the first screen, unchanged (Dee).
        own = null;
      }
      return;
    } finally {
      busy = false;
    }
    if (gone) return;
    own = null;
    // Not on: the setup was made before the stop (the subscription warning, or a check that did not pass); the line
    // is read again (null once set up), so it never names a program Rust would no longer use.
    if (!r.on) found = readPrograms();
    if (r.on) {
      notSaved = r.ownSaved === false;
      watch();
    } else if ("own" in r) {
      own = r.own.providers;
    } else {
      again = "turn_on";
      const lines = r.check.checks ?? [];
      const codes = lines.filter((l) => l.status === "fail").map((l) => l.code);
      const words = needsFixingFailure(failReasons(lines), codes);
      // Item 895 (Dee): the sentence that Batonly can remove them only where "Is everything ready?" offers that (the
      // same rule as its "Remove them…": not with Codex installed, and only settings it knows how to remove).
      refused = lines.some((l) => l.status === "fail" && l.code === "openclaw_settings_refused");
      const removable = lines
        .filter((l: CheckLine) => l.status === "fail" && l.code === "openclaw_settings_refused" && l.params?.codex_installed !== "true")
        .flatMap((l: CheckLine) => removableSettings(l.params));
      // C105 (Dee): the next step names "Remove it" for one setting, "Remove them" for more.
      failure = removable.length > 0 ? { ...words, cause: `${words.cause} ${removeOfferLine(removable.length)}` } : words;
    }
  }
</script>

{#snippet programLine()}
  {#if line}
    <p class="muted small" data-testid="share-start-program">
      {PROGRAM_LINE[line.shares]}
      <button class="link" disabled={busy} onclick={other} data-testid="share-start-other">{PROGRAM_LINK[line.other]}</button>
    </p>
  {/if}
{/snippet}

{#if own}
  <SubscriptionWarning
    providers={own}
    {busy}
    onContinue={() => void press(true)}
    onUseKey={() => {
      own = null;
      keyBack = true;
    }} />
{:else}
  <section class="start" aria-labelledby="share-start-title" data-testid="share-start">
    <h2 id="share-start-title">{SHARE_START_TITLE}</h2>
    {#if !versionNotice}<p data-testid="share-start-text">{SHARE_START_TEXT}</p>{/if}
    <p class="muted" data-testid="share-start-background">{BACKGROUND_LINE}</p>
    {#if starting}
      <p class="muted" role="status" data-testid="share-start-starting">{STARTING_WATCH_LINE}</p>
      {#if notSaved}<p class="muted" data-testid="share-start-not-saved">{OWN_NOT_SAVED}</p>{/if}
    {:else if failure && refused}
      <!-- Item 895: the settings' own screen first (main's "Is everything ready?"), "Check again" beside it, quieter. -->
      <FailureBox {failure} busy={busy} testid="share-start-failed" />
      <div class="row">
        <button
          class="primary"
          disabled={busy}
          onclick={() => void Promise.resolve().then(() => showCheck()).catch(() => {})}
          data-testid="share-start-show-settings">{SHOW_SETTINGS}</button>
        <button disabled={busy} onclick={() => void press()} data-testid="share-start-failed-fix">{failure.fix.label}</button>
      </div>
      {@render programLine()}
    {:else if failure}
      <FailureBox
        {failure}
        busy={busy}
        onFix={() => {
          if (failure?.fix.action === "open_box_setup") {
            void Promise.resolve().then(() => showBoxSetup()).catch(() => {});
          } else if (again === "watch") {
            watch();
          } else {
            void press();
          }
        }}
        testid="share-start-failed" />
      {#if !versionNotice}{@render programLine()}{/if}
    {:else}
      <button class="primary" disabled={busy} onclick={() => void press()} data-testid="share-start-turn-on">{TURN_ON}</button>
      {@render programLine()}
      {#if keyBack}<p class="muted" data-testid="share-start-use-key">{OWN_USE_KEY_BACK}</p>{/if}
    {/if}
  </section>
{/if}

<style>
  .muted {
    color: var(--muted, #6b7280);
  }
  .small {
    font-size: 0.85em;
  }
  .row {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
    margin-top: 8px;
  }
  .link {
    background: none;
    border: none;
    padding: 0;
    color: var(--accent, inherit);
    text-decoration: underline;
    cursor: pointer;
    font: inherit;
  }
</style>
