<script lang="ts">
  import { escapeCloses } from "../lib/sheet";
  // "Turn sharing on" (G27, #1275): the way back after a removal, and for a set-up folder whose service is
  // not running. It is Keep sharing on that folder: Rust asks its usual install or Turn on question. No pairing,
  // no key read or copied here. Once the service runs it lists who is paired (read through the connector), and
  // offers a new pairing when nobody is, because the setup flow refuses a set-up folder.
  import { onDestroy, onMount } from "svelte";
  import { api } from "../lib/api";
  import { AGAIN_UNKNOWN_LINE, ON_RECHECK_MS, boundedRead, SHARING_STATE_WORDS, SHARING_WATCH, STARTING_WATCH_LINE, watchUntil, type WatchTimes, TROUBLE_WORDS, againWords, againErrorText, noModelKey, restartErrorText, type SharingTrouble, TURN_ON_IN_SHARING_WINDOW } from "../lib/shareFlow";
  import { KEY_CHECK_CODES, checkPassed, checkShowsFailure, needsFixing, type CheckLine } from "../lib/shareSetup";
  import { CHECK_AGAIN } from "../lib/checkWords";

  import { shareSetupApi } from "../lib/shareSetupApi";
  import { OWN_NOT_SAVED, OWN_USE_KEY_BACK, needsConfirmation, subscriptionProviders } from "../lib/ownDevices";
  import { ownDevicesApi } from "../lib/ownDevicesApi";
  import ShareKeyStep from "./ShareKeyStep.svelte";
  import ShareSetupCheck from "./ShareSetupCheck.svelte";
  import SubscriptionWarning from "./SubscriptionWarning.svelte";
  import { looksLikeOwnMark } from "../lib/shareDevices";
  import TermsSharing from "./TermsSharing.svelte";
  import { shareFlowApi } from "../lib/shareFlowApi";
  import { copyDetails, failureDetails, failureFor, startFailure, type Failure } from "../lib/failure";
  import { failureCode } from "../lib/vitals";
  import FailureBox from "./FailureBox.svelte";
  import { openFailure } from "../lib/sharingOpenFailure";
  import { offersCopy } from "../lib/failureWords";
  import type { SharingState } from "../lib/shareFlow";
  import ShareLeftOver from "./ShareLeftOver.svelte";
  import PausedBox from "./PausedBox.svelte";

  // `on` (G28-S1): sharing already runs, so there is nothing to ask: who is paired, "Pair someone", the Sharing screen.
  // `atCheck` (#1490): opened by "Share an agent from this computer" for a setup that exists: straight to its check, "Is
  // everything ready?", with "Check again"; a passing check goes on as "Turn sharing on" does.
  let { onClose, onPairNew, onDevices, onRemove, platform = "mac", on = false, atCheck = false, watchTimes = SHARING_WATCH, recheckMs = ON_RECHECK_MS }: { onClose: () => void; onPairNew?: () => void; onDevices?: () => void; onRemove?: () => void; platform?: "mac" | "windows"; on?: boolean; atCheck?: boolean; watchTimes?: WatchTimes; recheckMs?: number } = $props();
  const words = $derived(againWords(platform));

  let rewrite = $state(false);

  let dialog: HTMLDialogElement;
  let cancelBtn = $state<HTMLButtonElement>();
  let doneBtn = $state<HTMLButtonElement>();
  let busy = $state(false);
  let error = $state<string | null>(null);
  // The code of a failed turn-on with no words of its own, for "Copy details".
  let errorCode = $state<string | null>(null);
  // #1842: the `sharing` window that could not be opened.
  let openFailed = $state<Failure | null>(null);
  let copiedErr = $state<boolean | null>(null);
  let sharing = $state<SharingState | null>(null);
  // C61: the cause code while sharing is paused (the box under "Sharing is paused.").
  let pausedCause = $state<string | null>(null);
  $effect(() => {
    if (sharing !== "paused") {
      pausedCause = null;
      return;
    }
    let stale = false;
    shareFlowApi
      .pausedCause()
      .then((c) => {
        if (!stale) pausedCause = c;
      })
      .catch(() => {});
    return () => {
      stale = true;
    };
  });
  let confirmed = $state(false);
  const asked = $derived(on || confirmed);
  let looked = $state(false);
  // needs_restart and "can't tell" have their own words and ways on (G28R-S1, S3).
  let trouble = $state<SharingTrouble | null>(null);
  let paired = $state<{ count: number; names: string[]; others: boolean } | null | undefined>(undefined);

  // Newest look wins: two can be under way (G28c-N9).
  let looks = 0;
  // Counts finished looks: what the re-read while "Sharing is on" is shown (below) waits on.
  let lookDone = $state(0);
  // Sharing read as on at some point: a later off is then "stopped", on either way in (#1393).
  let wasOn = $state(false);
  // The last re-read did not answer: the screen keeps what it knew and says so (the next re-read is still set).
  let cantTell = $state(false);
  async function look(focus = true) {
    const mine = ++looks;
    let read: SharingState | null;
    try {
      read = await shareFlowApi.sharing();
    } catch {
      read = null;
    }
    if (mine !== looks) return;
    sharing = read;
    try {
      const t = sharing === "on" || sharing === "paused" ? null : ((await shareFlowApi.trouble()) ?? null);
      if (mine !== looks) return;
      trouble = t;
    } catch {
      if (mine !== looks) return;
      // In the sharing view an unread state is "can't tell", not "not running".
      trouble = on ? "unknown" : null;
    }
    looked = true;
    // C61: paused runs too, so it clears a wait that ran out as on does.
    if (sharing === "on" || sharing === "paused") {
      wasOn = true;
      // C106 (Randy): on is on; a wait that ran out meanwhile says nothing more.
      timedOut = false;
      startError = null;
      deniedBox = null;
    }
    cantTell = false;
    lookDone++;
    if (sharing === "on") {
      let p: Awaited<ReturnType<typeof shareFlowApi.paired>> | null;
      try {
        p = await shareFlowApi.paired();
      } catch {
        p = null;
      }
      if (mine !== looks) return;
      paired = p;
    }
    if (focus) doneBtn?.focus();
  }

  // #1321: after "Turn sharing on" or "Restart sharing", or opened while sharing is starting, the screen reads again
  // by itself until sharing is on or needs a restart, for a bounded time. "Check again" starts that over. An "off"
  // read is said as starting only after this screen turned sharing on (`expectOn`); otherwise off ends the watch.
  let watching = $state(false);
  let expectOn = $state(false);
  // The watch ran out without seeing sharing on: the last read is not said as fact.
  let timedOut = $state(false);
  let stopWatch: (() => void) | null = null;
  // #1473: the connector's reason for not starting, if it said one; the timed-out line says it instead of "may still be starting".
  let startError = $state<Failure | null>(null);
  // C106 (Tess, Mac, 17 Dec): the owner denied the keychain prompt (`key_store_canceled`). The screen says so in Dee's
  // words at once, whatever it showed (also when sharing read as off after it was on), stops waiting and stops
  // re-reading; its button presses "Turn sharing on" again, which takes the words away. Cleared by an "on" read.
  const DENIED = "key_store_canceled";
  let deniedBox = $state<Failure | null>(null);
  let denied = false;
  async function startDenied(): Promise<boolean> {
    try {
      return (await boundedRead(() => shareFlowApi.startError(), recheckMs)) === DENIED;
    } catch {
      return false;
    }
  }
  // Which watch is the current one: a read of an older one that ends late sets nothing.
  let watchNo = 0;
  function showDenied() {
    // A read of "on" that came meanwhile wins (`look` clears the box too).
    if (closed || sharing === "on") return;
    stopWatch?.();
    stopWatch = null;
    watching = false;
    timedOut = false;
    startError = null;
    deniedBox = failureFor(DENIED);
  }
  async function ended(out: boolean) {
    let said: Failure | null = null;
    if (out) {
      try {
        said = startFailure(await boundedRead(() => shareFlowApi.startError(), recheckMs));
      } catch {
        said = startFailure(null);
      }
      // A denial that came only now (after the wait) is said too.
      if (said.code === DENIED && !closed && !watching && sharing !== "on") {
        showDenied();
        return;
      }
    }
    // A newer watch has started meanwhile: its own end says.
    if (closed || watching) return;
    // C106 (Randy): the last read of the wait may have answered on meanwhile.
    const stillOut = out && sharing !== "on" && sharing !== "paused";
    startError = stillOut ? said : null;
    timedOut = stillOut;
  }
  function watch() {
    stopWatch?.();
    stopWatch = null;
    if (closed) return;
    const mine = ++watchNo;
    denied = false;
    watching = true;
    timedOut = false;
    startError = null;
    deniedBox = null;
    const endWatch = watchUntil(
      async () => {
        if (closed) return true;
        const was = sharing;
        await look(false);
        if (closed) return true;
        // Its buttons change when it turns on: the keyboard goes to Done, as after a press.
        if (sharing === "on" && was !== "on") doneBtn?.focus();
        if (sharing !== "on" && !closed && (await startDenied()) && mine === watchNo) {
          denied = true;
          return true;
        }
        return sharing === "on" || sharing === "paused" || trouble === "restart" || (sharing === "off" && !expectOn);
      },
      (why) => {
        watching = false;
        stopWatch = null;
        if (denied) {
          denied = false;
          showDenied();
          return;
        }
        void ended(why === "timed_out");
      },
      watchTimes,
    );
    // A watch with no time left has already ended.
    if (watching) stopWatch = endWatch;
  }
  // #1393: while "Sharing is on" is shown (either way in) it is read again, so a service that stopped meanwhile
  // (Batonly moved to the Trash) is said as off and not left on screen. One read at a time, each bounded: the next is
  // set after the last one finished. A read that fails or hangs keeps what the screen knew, says "can't tell", and
  // does not end the re-reading.
  async function recheck() {
    const mine = looks;
    let read: SharingState | null = null;
    try {
      read = await boundedRead(() => shareFlowApi.sharing(), recheckMs);
    } catch {
      read = null;
    }
    if (closed || mine !== looks) return;
    // C106 (#1853; Tess, Windows, 17 Dec): after a start watch that ran out, only an "on" answer changes the screen: it
    // turns to "Sharing is on" by itself, and the timed-out words go.
    if (timedOut && sharing !== "on" && sharing !== "paused") {
      // `look` clears the timed-out words only once it reads on too (Randy: a look that answers otherwise keeps them).
      if (read === "on" || read === "paused") await look();
      else if (!closed && mine === looks && (await startDenied())) {
        showDenied();
        return;
      }
      lookDone++;
      return;
    }
    if (read === null || read === "unknown") {
      cantTell = true;
      lookDone++;
      return;
    }
    if (read === sharing && (read === "on" || read === "paused")) {
      cantTell = false;
      lookDone++;
      return;
    }
    // Off or starting: that answer is kept as it is. Only the trouble is read after it, and a read of that failing
    // does not take the answer back (it says nothing more than the answer did).
    const again = ++looks;
    sharing = read;
    cantTell = false;
    let t: SharingTrouble | null = null;
    try {
      t = (await boundedRead(() => shareFlowApi.trouble(), recheckMs)) ?? null;
    } catch {
      t = null;
    }
    if (closed || again !== looks) return;
    trouble = t;
    lookDone++;
  }
  $effect(() => {
    void lookDone;
    // Also after a start watch that ran out (C106): the screen keeps reading until sharing is on.
    if (closed || deniedBox !== null || (sharing !== "on" && sharing !== "paused" && !(timedOut && !watching))) return;
    const t = setTimeout(() => void recheck(), recheckMs);
    return () => clearTimeout(t);
  });
  function unwatch() {
    stopWatch?.();
    stopWatch = null;
    watching = false;
    timedOut = false;
  }
  // Watched only while it may still come on by itself.
  function watchIfStarting() {
    if (sharing === "on" || sharing === "paused" || trouble === "restart" || (sharing === "off" && !expectOn)) unwatch();
    else watch();
  }
  async function checkAgain() {
    await look();
    if (expectOn || sharing === "starting") watchIfStarting();
  }
  onDestroy(() => {
    closed = true;
    unwatch();
  });

  // G14A4-3: the setup can't be entered again once the folder exists, so the way back asks for what it would have:
  // a missing model key and the subscription warning (Sam's choice B). A check that can't run stops the turn-on.
  // "check" (#1490): the check's lines, "Is everything ready?"; a setup that needs fixing stays here, nothing turned on.
  let step = $state<null | "key" | "own" | "check">(null);
  let providers = $state<string[]>([]);
  let missingKey = $state(false);
  let notSaved = $state(false);

  let lines = $state<CheckLine[] | null>(null);
  // Whether the check's answer says the app sees the shared agent's model uses an API key.
  let apiKeySeen = $state(false);
  // While the check runs nothing is being turned on: it is said as a check, and Cancel works (G28c-N2).
  let checking = $state(false);
  let closed = false;
  let note = $state<string | null>(null);
  // The check could not run (any refusal but busy or timed out): as before #1490, that stops nothing (G28e-N2).
  // C44 part 3b (Randy): a check that can't run stops the turn-on, as on the first turn-on: the same box, with the
  // code's own words or the general ones and "Try again". It used to stop nothing (G28e-N2), which let a subscription
  // sign-in through without its warning.
  let checkFailure = $state<Failure | null>(null);

  /**
   * Runs the check; false when it is busy, timed out, can't run or the screen closed (the error is said). Nothing is
   * turned on without lines (C44 part 3b: a check that can't run now stops, as on the first turn-on).
   */
  async function runCheck(): Promise<boolean> {
    checking = true;
    error = null;
    note = null;
    missingKey = false;
    notSaved = false;
    lines = null;
    apiKeySeen = false;
    checkFailure = null;
    let stillRunning = false;
    let checkTimedOut = false;
    let failedCode: string | null = null;
    try {
      const result = await shareSetupApi.check();
      lines = result.lines;
      apiKeySeen = result.apiKeySeen;
    } catch (e) {
      lines = null;
      apiKeySeen = false;
      // A check already under way (the window may have stopped waiting for it) is not "no lines": ask again later (G28d-S1).
      const code = typeof e === "object" && e !== null && "code" in e ? String((e as { code: unknown }).code) : "";
      stillRunning = code === "share_check_busy";
      checkTimedOut = code === "share_check_timeout";
      if (!stillRunning && !checkTimedOut) failedCode = code || "unknown";
    }
    checking = false;
    if (closed) return false;
    if (failedCode !== null) {
      const words = failureFor(failedCode);
      checkFailure = words.unknown && words.title === failureFor(null).title ? failureFor(failedCode, { fix: "try_again" }) : words;
      return false;
    }
    if (stillRunning || checkTimedOut) {
      const press = step === "check" ? "“Check again”" : "“Turn sharing on”";
      // Off is the safe side: nothing is turned on until the check has answered (G28e-S1).
      error = stillRunning
        ? `Batonly is still checking this agent. Wait a moment, then press ${press} again.`
        : `The check of this agent did not finish in time, so nothing was turned on. Look at whether the agent starts and whether this computer is online, then press ${press} again. If it stays like this, restart Batonly.`;
      return false;
    }
    return true;
  }

  async function again() {
    if (busy) return;
    busy = true;
    // C106 (Randy): a press starts over; the re-read after a wait that ran out stops (`turnOn` watches again).
    timedOut = false;
    startError = null;
    if (!(await runCheck())) {
      busy = false;
      return;
    }
    await afterCheck();
  }

  // What a check that answered leads to. #1472, #1490: "Needs fixing" is not a finished setup: its check stays on screen
  // with the reason and "Check again", and nothing is turned on (not even by the key screen's "Not now"). Only a result
  // whose one failing line is the missing key keeps the key screen.
  async function afterCheck() {
    if (needsFixing(lines)) {
      step = "check";
      busy = false;
      return;
    }
    if (lines?.some((l) => KEY_CHECK_CODES.includes(l.code))) {
      step = "key";
      busy = false;
      return;
    }
    await ownThenOn();
  }

  // #1490: "Check again" on the check, and the first look when opened `atCheck`: the lines only, nothing turned on.
  async function checkOnly() {
    if (busy) return;
    busy = true;
    step = "check";
    await runCheck();
    busy = false;
  }

  // "Continue" from a check that passed: the same way on as a passing "Turn sharing on".
  async function goOn() {
    if (busy || !(lines !== null && checkPassed(lines))) return;
    busy = true;
    await afterCheck();
  }

  // Reached from the check, and from "Not now" on the key screen (G28c-S2).
  async function ownThenOn() {
    busy = true;
    notSaved = false;
    // At turn sharing on again: the box shows unless the app sees the agent uses an API key,
    // including a recorded or unseen sign-in; once ticked it is not asked again unless a new sign-in appears.
    if (needsConfirmation(lines, await ownDevicesApi.read(), apiKeySeen)) {
      providers = subscriptionProviders(lines);
      step = "own";
      busy = false;
      return;
    }
    await turnOn();
  }

  async function turnOn() {
    if (closed) return;
    busy = true;
    error = null;
    openFailed = null;
    errorCode = null;
    copiedErr = null;
    step = null;
    deniedBox = null;
    try {
      await shareFlowApi.keepSharing(true);
      confirmed = true;
      expectOn = true;
      await look();
      watchIfStarting();
    } catch (e) {
      if (failureCode(e) === TURN_ON_IN_SHARING_WINDOW) {
        // C44 part 3b: turning on would install; only the `sharing` window does that. C108: with its question up.
        // A failed open keeps this dialog and says why (#1842), with "Try again".
        try {
          openFailed = null;
          await api.sharingOpen("turn_on_ask");
          dialog.close();
        } catch (e2) {
          openFailed = openFailure(e2);
        }
        return;
      }
      error = againErrorText(e, platform);
      errorCode = failureCode(e);
      missingKey = noModelKey(e);
    } finally {
      busy = false;
    }
  }

  async function confirmOwn() {
    if (busy) return;
    busy = true;
    try {
      await ownDevicesApi.confirm(providers, null);
    } catch {
      // Never a stop; said before going on (claim 7).
      notSaved = true;
      busy = false;
      return;
    }
    await turnOn();
  }

  async function restart() {
    if (busy) return;
    busy = true;
    error = null;
    errorCode = null;
    copiedErr = null;
    try {
      await shareFlowApi.restart();
      expectOn = true;
      await look();
      watchIfStarting();
    } catch (e) {
      error = restartErrorText(e, platform);
      errorCode = failureCode(e);
    } finally {
      busy = false;
    }
  }

  onMount(() => {
    dialog.showModal();
    // The safe button first, as on the removal screen.
    cancelBtn?.focus();
    if (atCheck && !on) void checkOnly();
    if (on)
      void look().then(() => {
        if (sharing === "starting") watchIfStarting();
      });
    void (async () => {
      try {
        rewrite = await shareFlowApi.needsRewrite();
      } catch {
        // Unknown: the system question still names what is written.
      }
    })();
  });
</script>

<dialog
  class="sheet"
  onkeydown={escapeCloses}
  bind:this={dialog}
  onclose={() => { closed = true; unwatch(); onClose(); }}
  oncancel={(e) => {
    if (busy && !checking) e.preventDefault();
  }}
  aria-labelledby="again-title">
  <div class="body">
    <p class="eyebrow">Share an agent</p>
    {#if asked && deniedBox}
      <h2 id="again-title">Almost there</h2>
      <FailureBox failure={deniedBox} busy={busy} onFix={() => void turnOn()} testid="again-denied" fixTestid="again-denied-turn-on" />
    {:else if !asked && step === "key"}
      <h2 id="again-title">{words.title}</h2>
      <ShareKeyStep onSaved={() => { step = null; void again(); }} onLater={() => { if (needsFixing(lines)) step = "check"; else { step = null; void ownThenOn(); } }} disabled={busy} />
    {:else if !asked && step === "own"}
      <h2 id="again-title">{words.title}</h2>
      <SubscriptionWarning {providers} {busy} onContinue={() => void confirmOwn()} onUseKey={() => { step = null; note = OWN_USE_KEY_BACK; }} />
      {#if notSaved}
        <p class="muted" role="status" data-testid="own-not-saved">{OWN_NOT_SAVED}</p>
        <button disabled={busy} onclick={() => void turnOn()} data-testid="own-go-on">Continue without saving</button>
      {/if}
    {:else if !asked && step === "check"}
      <h2 id="again-title">Is everything ready?</h2>
      <ShareSetupCheck {lines} busy={checking} onKey={() => (step = "key")} onRecheck={checkOnly} fixTestid="again-check-again" revealRemove={atCheck} />
      <p data-testid="again-what">{words.what}</p>
      {#if rewrite}<p data-testid="again-rewrite">{platform === "windows" ? words.rewriteWindows : words.rewrite}</p>{/if}
      <p class="muted" data-testid="again-keeps">{words.keeps}</p>
    {:else if !asked}
      <h2 id="again-title">{words.title}</h2>
      <p data-testid="again-what">{words.what}</p>
      {#if rewrite}<p data-testid="again-rewrite">{platform === "windows" ? words.rewriteWindows : words.rewrite}</p>{/if}
      <p class="muted" data-testid="again-keeps">{words.keeps}</p>
      <p class="muted" data-testid="again-end-how">{words.endHow}</p>
    {:else if on && !looked}
      <h2 id="again-title">Share an agent</h2>
      <p class="muted" data-testid="again-looking">Looking…</p>
    {:else if sharing === "on"}
      <h2 id="again-title">Sharing is on</h2>
      <p data-testid="again-done">{words.done}</p>
      {#if cantTell}<p class="muted" role="status" data-testid="again-cant-tell">{TROUBLE_WORDS.cantTell}</p>{/if}
      <ShareLeftOver />
      {#if paired === undefined}
        <p class="muted" data-testid="again-looking">Looking…</p>
      {:else if paired === null}
        <p class="muted" data-testid="again-unlisted">{words.unlisted}</p>
      {:else if paired.count === 0 && paired.others}
        <p class="muted" data-testid="again-unlisted">{words.unlisted}</p>
      {:else if paired.count === 0}
        <p data-testid="again-nobody">{words.nobody}</p>
      {:else}
        <p class="muted" data-testid="again-paired">{words.paired}</p>
        <ul data-testid="again-names">
          <!-- G14A4-8: a name that reads like the own-device mark is quoted, as on the Sharing screen. -->
          {#each paired.names as n, i (i)}<li>{looksLikeOwnMark(n) ? `“${n}”` : n}</li>{/each}
          {#if paired.count > paired.names.length}<li>{words.more} {paired.count - paired.names.length}</li>{/if}
          {#if paired.others}<li data-testid="again-notread">{words.notRead}</li>{/if}
        </ul>
      {/if}
      <p class="muted" data-testid="again-end-how">{words.endHow}</p>
    {:else if sharing === "paused"}
      <!-- C61 (#1462): running, and the lockdown refuses the runtime: never "Sharing is on" (Dee's words). -->
      <h2 id="again-title">{SHARING_STATE_WORDS.paused}</h2>
      <PausedBox cause={pausedCause} />
      {#if cantTell}<p class="muted" role="status" data-testid="again-cant-tell">{TROUBLE_WORDS.cantTell}</p>{/if}
    {:else if trouble === "restart"}
      <h2 id="again-title">{TROUBLE_WORDS.restartTitle}</h2>
      <p data-testid="again-restart-why">{TROUBLE_WORDS.restart}</p>
    {:else if trouble === "unknown"}
      <h2 id="again-title">{TROUBLE_WORDS.unknownTitle}</h2>
      <p data-testid="again-unknown">{TROUBLE_WORDS.unknown}</p>
      <TermsSharing settings />
      {#if onRemove}<button onclick={() => onRemove()} data-testid="again-remove">{TROUBLE_WORDS.remove}</button>{/if}
    {:else if (on || wasOn) && sharing === "off" && !((watching || timedOut) && expectOn)}
      <!-- G28b-S2: opened for sharing that runs, and it no longer does: nothing is coming. -->
      <h2 id="again-title">{TROUBLE_WORDS.offTitle}</h2>
      <p data-testid="again-off">{TROUBLE_WORDS.off}</p>
    {:else}
      <h2 id="again-title">Almost there</h2>
      {#if !watching && timedOut && (sharing === "starting" || (sharing === "off" && expectOn)) && startError}
        <FailureBox failure={startError} busy={busy} onFix={() => void checkAgain()} testid="again-failure" fixTestid="again-check" />
      {:else}
      <p class="muted" data-testid="again-starting">
        {watching && (sharing === "starting" || (sharing === "off" && expectOn)) ? STARTING_WATCH_LINE : sharing === "starting" ? words.starting : sharing === "unknown" || sharing === null ? TROUBLE_WORDS.cantTell : words.notRunning}
      </p>
      {/if}
    {/if}

    <p class="sr" role="status" data-testid="again-working">{checking ? "Checking…" : busy ? words.working : ""}</p>
    {#if note}<p class="muted" role="status" data-testid="again-note">{note}</p>{/if}
    {#if checkFailure && !asked}
      <FailureBox failure={checkFailure} busy={busy} onFix={() => void (step === "check" ? checkOnly() : again())} testid="again-check-failure" fixTestid="again-check-failure-fix" />
    {/if}
    {#if error}<p class="error" role="alert" data-testid="again-error">{error}</p>{/if}
    {#if openFailed}<FailureBox failure={openFailed} {busy} onFix={() => void turnOn()} testid="again-open-failed" />{/if}
    {#if error && (error === AGAIN_UNKNOWN_LINE || offersCopy(errorCode))}
      <p><button onclick={async () => (copiedErr = await copyDetails(errorCode))} data-testid="again-copy-details">Copy details</button></p>
      {#if copiedErr === true}<p class="muted" role="status" data-testid="again-copied">Copied.</p>{/if}
      {#if copiedErr === false}<p class="muted" role="status" data-testid="again-copy-failed">Batonly couldn't copy. Write down this: {failureDetails(errorCode)}</p>{/if}
    {/if}

    <div class="row-end">
      {#if !asked}
        {#if missingKey && step === null}
          <button disabled={busy} onclick={() => { missingKey = false; error = null; step = "key"; }} data-testid="again-add-key">Add the key</button>
        {/if}
        {#if step === "check"}
          {#if !checkShowsFailure(lines)}<button disabled={busy} onclick={() => void checkOnly()} data-testid="again-check-again">{CHECK_AGAIN}</button>{/if}
          <button class="primary" disabled={busy || !(lines !== null && checkPassed(lines))} onclick={() => void goOn()} data-testid="again-continue">{busy && !checking ? words.working : words.confirm}</button>
        {/if}
        {#if step === null}
          <button class="primary" disabled={busy} onclick={() => void again()} data-testid="again-confirm">{checking ? "Checking…" : busy ? words.working : words.confirm}</button>
        {/if}
        <button bind:this={cancelBtn} disabled={busy && !checking} onclick={() => dialog.close()} data-testid="again-cancel">Cancel</button>
      {:else}
        {#if sharing === "on" && onDevices}
          <button onclick={() => onDevices()} data-testid="again-devices">See who has access</button>
        {/if}
        {#if trouble === "restart"}
          <button class="primary" disabled={busy} onclick={() => void restart()} data-testid="again-restart">{TROUBLE_WORDS.restartNow}</button>
        {/if}
        {#if sharing !== "on" && !deniedBox && !(!watching && timedOut && (sharing === "starting" || (sharing === "off" && expectOn)) && startError)}
          <button disabled={busy} onclick={() => void checkAgain()} data-testid="again-check">{words.check}</button>
        {/if}
        {#if sharing === "on" && onPairNew && paired !== undefined}
          <button onclick={() => onPairNew()} data-testid="again-pair">{words.pairNew}</button>
        {/if}
        <button bind:this={doneBtn} class="primary" onclick={() => dialog.close()} data-testid="again-close">{sharing === "on" ? "Done" : "Close"}</button>
      {/if}
    </div>
  </div>
</dialog>

<style>
  dialog {
    width: min(560px, 92vw);
    max-height: 90vh;
    padding: 0;
    border: 1px solid var(--line);
    border-radius: 14px;
    background: var(--bg);
    color: var(--text);
    box-shadow: 0 24px 60px rgb(0 0 0 / 0.25);
  }
  dialog::backdrop {
    background: rgb(15 23 42 / 0.35);
  }
  .body {
    display: grid;
    gap: 12px;
    padding: 20px 22px;
  }
  h2,
  p {
    margin: 0;
  }
  h2 {
    font-size: 18px;
  }
  .eyebrow {
    font-size: 12px;
    font-weight: 600;
    color: var(--muted);
    margin-bottom: -8px;
  }
  .muted {
    color: var(--muted);
    font-size: 13px;
  }
  ul {
    margin: 0;
    padding-left: 18px;
    font-size: 14px;
  }
  .sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
  }
  .error {
    font-size: 13px;
    color: var(--danger);
  }
  .row-end {
    display: flex;
    gap: 8px;
    justify-content: flex-end;
    flex-wrap: wrap;
  }
</style>
