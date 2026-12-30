<script lang="ts">
  import { escapeCloses } from "../lib/sheet";
  import { onMount, untrack } from "svelte";
  import { api } from "../lib/api";
  import { copyText } from "../lib/clipboard";
  import { countdown, newerPairing, quotedDevice, shortId, sixWordsRefusal } from "../lib/format";
  import { kept, PAIR_NAME } from "../lib/kept";
  import { pairDialogWords } from "../lib/pairingWords";
  import { COMPARE_WORDS, pairEndedText, pairFailedText, wordsLabel } from "../lib/reverify";
  import { DOWNLOAD_URL } from "../lib/site";
  import { pause, SETTLE_MS } from "../lib/steady";
  import type { LinkRelay, PairingView } from "../lib/types";

  let {
    onClose,
    incoming = null,
    onShare,
  }: {
    onClose: () => void;
    incoming?: { link: string; seq: number } | null;
    /** Opens the sharing screen; absent where it can't be opened here (#1341). */
    onShare?: () => void;
  } = $props();

  // What this pairing is for, from whether the sharing screen can be opened here (#1341).
  const words = $derived(pairDialogWords(onShare !== undefined));

  // Kept by the Rust side, in the data directory (lib/kept.ts, AD-10). Only a convenience.
  function loadName(): string {
    return kept.getItem(PAIR_NAME) ?? "";
  }
  function saveName(n: string) {
    kept.setItem(PAIR_NAME, n);
  }

  let dialog: HTMLDialogElement;
  let view = $state<PairingView | null>(null);
  // "join" or "show": which form to show before a session starts.
  let how = $state<"join" | "show">("join");
  let link = $state("");
  let name = $state(loadName());
  let busy = $state(false);
  let error = $state<string | null>(null);
  let qr = $state<string | null>(null);
  let now = $state(Date.now());
  let copied = $state<"link" | "app" | "download" | null>(null);

  // The relay the pasted link names, shown before Pair is pressed: pressing
  // it connects there, and that relay learns this computer's address and
  // device key. Parsed only; nothing is contacted.
  // Kept with the link it was worked out for, so a note for an earlier link
  // never shows while the new one is being parsed.
  let linkRelay = $state<{ link: string; relay: LinkRelay } | null>(null);
  const shownRelay = $derived(linkRelay && linkRelay.link === link.trim() ? linkRelay.relay : null);
  let relaySeq = 0;
  $effect(() => {
    const l = link.trim();
    const seq = ++relaySeq;
    if (how !== "join" || !l) {
      linkRelay = null;
      return;
    }
    api
      .pairLinkRelay(l)
      .then((r) => {
        if (seq === relaySeq) linkRelay = r ? { link: l, relay: r } : null;
      })
      .catch(() => {
        if (seq === relaySeq) linkRelay = null;
      });
  });

  // A link opened from outside (each handled once). It is never put in the
  // form by itself: it is offered, and only "Use it" fills it in, so a key
  // pressed while the dialog comes up can't start a session with it
  // (audit AD-06). The user then presses Pair and compares the words.
  let handled = 0;
  // When the last one arrived: the form takes no submit right after.
  let linkAt = 0;
  let offered = $state<string | null>(null);
  // More than one link arrived before the user chose: don't let a later one
  // quietly take the place of the one they meant.
  let several = $state(false);
  function useLink(l: string) {
    how = "join";
    link = l;
    offered = null;
    several = false;
  }
  $effect(() => {
    const inc = incoming;
    if (!inc || inc.seq === handled) return;
    handled = inc.seq;
    linkAt = Date.now();
    untrack(() => {
      if (link.trim() === inc.link) return; // already there
      if (offered !== null && offered !== inc.link) several = true;
      else offered = inc.link;
    });
  });
  // An answer is on its way: no second click until the next view.
  let deciding = $state(false);
  // What the compare step shows: the session, the device, its words and
  // the warning over them. The answer buttons pause when it comes up and
  // whenever it changes, so a press meant for what was there a moment ago
  // does nothing. "Yes, the same" is one press here, then the system dialog,
  // which shows the words again and is the real confirmation (AD-09).
  const comparing = $derived(
    view?.stage === "confirm"
      ? JSON.stringify([view.id, view.peer.device_id, view.peer.words, view.peer.code_version ?? null, view.leaked])
      : null,
  );
  let settling = $state(false);
  const settle = pause((p) => (settling = p));
  $effect(() => {
    const shown = comparing;
    untrack(() => {
      if (shown !== null) settle.touch();
    });
  });
  // The window was closed; a session that starts after that is cancelled.
  let gone = false;

  const active = $derived(view !== null && view.stage !== "paired" && view.stage !== "failed");
  const left = $derived(view?.stage === "link" ? countdown(view.expires_at, now) : null);

  function take(next: PairingView, isReply: boolean) {
    if (!newerPairing(view, next, isReply)) return;
    const hadLink = view?.stage === "link" && view.id === next.id;
    if (view?.id !== next.id || view.stage !== next.stage) {
      error = null;
      deciding = false;
    }
    view = next;
    if (next.stage === "link" && !hadLink) void loadQr(next.id);
    if (next.stage !== "link") qr = null;
  }

  async function loadQr(id: number) {
    try {
      const svg = await api.pairingQr();
      if (view?.id === id && view.stage === "link") qr = svg;
    } catch {
      // The link text still works.
    }
  }

  let heading: HTMLHeadingElement;
  onMount(() => {
    dialog.showModal();
    // Opened by a link from outside: the keyboard starts on the heading,
    // not on a control of the form, so keys meant for the window that was
    // in front do nothing here.
    if (incoming) heading.focus();
    const timer = setInterval(() => (now = Date.now()), 1000);
    let off: (() => void) | null = null;
    let closed = false;
    (async () => {
      const unlisten = await api.onPairingChanged((v) => take(v, false));
      if (closed) return unlisten();
      off = unlisten;
      // Pick up a session that is still running (the dialog was closed and reopened).
      const current = await api.pairingState().catch(() => null);
      if (current && current.stage !== "paired" && current.stage !== "failed") take(current, false);
    })();
    return () => {
      closed = true;
      clearInterval(timer);
      settle.stop();
      off?.();
    };
  });

  async function start(e: SubmitEvent) {
    e.preventDefault();
    // A link just arrived and raised the window: a key on its way to
    // whatever was in front is not a press of Pair.
    if (Date.now() - linkAt < SETTLE_MS) {
      error = "A pairing link was just opened. Wait a moment, then press Pair again.";
      return;
    }
    error = null;
    busy = true;
    const n = name.trim() || null;
    saveName(name.trim());
    try {
      const first = await api.pairStart(how === "join" ? { how, link: link.trim(), name: n } : { how, name: n });
      // Closed while starting: don't leave a session running unseen.
      if (gone) return void api.pairCancel(first.id).catch(() => {});
      take(first, true);
      offered = null;
      several = false;
    } catch (err) {
      error = String(err);
    } finally {
      busy = false;
    }
  }

  async function decide(matched: boolean) {
    if (view?.stage !== "confirm" || deciding || settling) return;
    const id = view.id;
    const role = view.role;
    error = null;
    deciding = true;
    try {
      await api.pairDecide(id, view.peer.device_id, matched);
    } catch (err) {
      const code = String(err);
      // "check_ended": the words had left the screen, so no box was shown. Once the window has moved on to the
      // ending the other side caused, that ending's own sentence is enough (Dee).
      if (code === "check_ended") {
        error = view?.id === id && view.stage === "confirm" ? pairEndedText(role) : null;
      } else {
        // "not_confirmed": the system dialog that follows "Yes, the same" wasn't answered yes.
        error = sixWordsRefusal(code) ?? code;
      }
      deciding = false;
      settle.touch();
    }
  }

  function cancel() {
    if (!view || !active) return;
    void api.pairCancel(view.id).catch(() => {});
  }

  function again() {
    view = null;
    qr = null;
    error = null;
    link = "";
  }

  async function copy(text: string, which: "link" | "app" | "download") {
    try {
      await copyText(text);
      // An earlier "Couldn't copy" no longer holds.
      error = null;
      copied = which;
      setTimeout(() => (copied = null), 2000);
    } catch {
      error = "Couldn't copy. Select the link and copy it instead.";
    }
  }

  // To the sharing screen instead: a session still running here ends first,
  // as closing the window would end it.
  // `closed` then skips its own cancel, so the session is asked to end once.
  let leftForShare = false;
  function toShare() {
    gone = true;
    cancel();
    leftForShare = true;
    dialog.close();
    onShare?.();
  }

  // Closing the window (Esc, or Close) stops a session that is still running.
  function closed() {
    gone = true;
    if (!leftForShare) cancel();
    onClose();
  }
</script>

{#snippet notForSharing()}
  <!-- Before the link is sent: a link made here can't lead to a shared agent (#1341). -->
  <p class="warn" data-testid="show-warn">
    {words.showWarn}
    {#if words.shareButton}<button type="button" onclick={toShare} data-testid="pair-to-share">{words.shareButton}</button>{/if}
  </p>
{/snippet}

<dialog class="sheet" onkeydown={escapeCloses} bind:this={dialog} onclose={closed} aria-labelledby="pair-title">
  <div class="body">
    <h2 id="pair-title" tabindex="-1" bind:this={heading}>Pair a device</h2>
    <p class="muted" data-testid="pair-intro">{words.intro}</p>

    {#if view === null}
      <form onsubmit={start}>
        <div class="choice" role="radiogroup" aria-label="How to pair">
          <label class="radio">
            <input type="radio" bind:group={how} value="join" />
            <span>
              <strong>I have a link</strong>
              <span class="muted" data-testid="join-hint">{words.joinHint}</span>
            </span>
          </label>
          <label class="radio">
            <input type="radio" bind:group={how} value="show" />
            <span>
              <strong>Make a link</strong>
              <span class="muted" data-testid="show-hint">{words.showHint}</span>
            </span>
          </label>
        </div>

        {#if several}
          <p class="note" role="status">
            Several pairing links were opened. Paste the one you want.
            <button
              type="button"
              onclick={() => {
                offered = null;
                several = false;
              }}>OK</button
            >
          </p>
        {:else if offered}
          <p class="note" role="status">
            A pairing link was just opened.
            <button type="button" onclick={() => offered && useLink(offered)}>Use it</button>
            <button type="button" onclick={() => (offered = null)}>Ignore</button>
          </p>
        {/if}

        {#if how === "join"}
          <label>
            <span>Link from the other device</span>
            <textarea
              bind:value={link}
              rows="3"
              placeholder="https://batonly.ai/pair#…"
              spellcheck="false"
              autocomplete="off"
              required
            ></textarea>
          </label>
          {#if shownRelay}
            {#if shownRelay.refused}
              <p class="warn relay" role="alert">
                This link uses the relay <strong>{shownRelay.host}</strong>, but this computer already uses a different
                one. A computer can use only one relay for now, so pairing will refuse it.
              </p>
            {:else if shownRelay.usual}
              <p class="note relay">Pairing connects to the relay <strong>{shownRelay.host}</strong>.</p>
            {:else}
              <p class="warn relay" role="alert">
                This link uses the relay <strong>{shownRelay.host}</strong>, not Batonly's usual one. Pairing connects
                there, and it learns this computer's address. Only continue if the other computer's owner told you to use
                it.
              </p>
            {/if}
          {/if}
        {:else}
          {@render notForSharing()}
          <!-- W4: install first, then invite; the invite lasts 15 minutes. -->
          <div class="install-first" data-testid="install-first">
            <p class="muted">
              They don't have Batonly yet? Send the download link first, then make the link when they're ready. Links
              last 15 minutes.
            </p>
            <div class="row">
              <code class="download">{DOWNLOAD_URL}</code>
              <button type="button" onclick={() => copy(DOWNLOAD_URL, "download")}>
                {copied === "download" ? "Copied" : "Copy download link"}
              </button>
            </div>
          </div>
        {/if}

        <label>
          <span>This computer's name <span class="muted">(the other device sees it)</span></span>
          <input bind:value={name} maxlength="64" placeholder="e.g. Alex's laptop" autocomplete="off" />
        </label>

        {#if error}<p class="error" role="alert">{error}</p>{/if}

        <div class="buttons">
          <button type="button" onclick={() => dialog.close()}>Cancel</button>
          <button class="primary" disabled={busy || (how === "join" && !link.trim())}>
            {how === "join" ? "Pair" : "Make link"}
          </button>
        </div>
      </form>
    {:else}
      {#if view.leaked && view.stage !== "failed"}
        <!-- A second answer to a link ends the session now (failed, pair.link_leaked); kept for a backend that only flags it. -->
        <p class="warn" role="alert">
          More than one device answered this link, so it may have reached someone else. Only accept the device whose
          screen shows exactly these words.
        </p>
      {/if}

      {#if view.stage === "connecting"}
        <p class="status" aria-live="polite">Connecting…</p>
      {:else if view.stage === "link"}
        {#if view.declined_one}
          <p class="note">You turned away a device whose words didn't match. Still waiting for the right one.</p>
        {/if}
        <p data-testid="link-step">{words.linkStep}</p>
        {@render notForSharing()}
        <div class="link">
          {#if qr}
            <div class="qr" aria-label="QR code of the link">{@html qr}</div>
          {/if}
          <div class="link-text">
            <textarea readonly rows="4" spellcheck="false" aria-label="Pairing link">{view.link}</textarea>
            <div class="row">
              <button type="button" onclick={() => view?.stage === "link" && copy(view.link, "link")}>
                {copied === "link" ? "Copied" : "Copy link"}
              </button>
              <button
                type="button"
                title="A batonly:// link: opens the Batonly app on the other device"
                onclick={() => view?.stage === "link" && copy(view.app_link, "app")}
              >
                {copied === "app" ? "Copied" : "Copy app link"}
              </button>
              {#if left}<span class="muted">Works once, for {left} more</span>{/if}
            </div>
            <p class="help">Anyone with this link can ask to pair. Send it only to the person you're pairing with.</p>
          </div>
        </div>
        <p class="status" aria-live="polite">Waiting for the other device…</p>
      {:else if view.stage === "peer_connecting"}
        <p class="status" aria-live="polite" data-testid="peer-connecting">
          A device is connecting… <span class="mono">({shortId(view.device_id)})</span>
        </p>
        <p class="help">
          Its safety words appear here as soon as they can be compared. There is nothing to compare or confirm yet.
        </p>
      {:else if view.stage === "confirm" || view.stage === "waiting"}
        <p>
          Pairing with <strong><bdi>{quotedDevice(view.peer.name, "a device with no name")}</bdi></strong>
        </p>
        <p class="label" data-testid="words-label">{wordsLabel()}</p>
        <ol class="words" aria-label={wordsLabel()}>
          {#each view.peer.words as w, i (i)}
            <li>{w}</li>
          {/each}
        </ol>
        {#if view.stage === "confirm"}
          <p>
            {COMPARE_WORDS}
          </p>
        {:else}
          <p class="status" aria-live="polite">You said they match. Waiting for the other device to confirm…</p>
        {/if}
      {:else if view.stage === "paired"}
        <p class="done" role="status">
          Paired with <strong><bdi>{quotedDevice(view.name, "the other device")}</bdi></strong>.
        </p>
        <p class="muted">Agents it shares with you appear under New task once it shares them.</p>
        {#if view.other_joiners > 0}
          <p class="warn">
            {view.other_joiners} other device{view.other_joiners === 1 ? "" : "s"} also answered the link. Make a new link
            next time, and share it only with the person you're pairing with.
          </p>
        {/if}
      {:else if view.stage === "failed"}
        <p class="error" role="alert" data-testid="pair-failed" data-code={view.code}>
          {pairFailedText(view)}
        </p>
      {/if}

      {#if error}<p class="error" role="alert">{error}</p>{/if}

      <div class="buttons">
        {#if view.stage === "confirm"}
          <button type="button" onclick={cancel}>Cancel</button>
          <button type="button" class="danger" disabled={deciding || settling} onclick={() => decide(false)}
            >No, different</button
          >
          <button type="button" class="primary" disabled={deciding || settling} onclick={() => decide(true)}
            >Yes, the same</button
          >
        {:else if active}
          <button type="button" onclick={cancel}>Cancel</button>
        {:else if view.stage === "failed"}
          <button type="button" onclick={() => dialog.close()}>Close</button>
          <button type="button" class="primary" onclick={again}>Try again</button>
        {:else}
          <button type="button" class="primary" onclick={() => dialog.close()}>Done</button>
        {/if}
      </div>
    {/if}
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
  .body,
  form {
    display: grid;
    gap: 10px;
  }
  .body {
    padding: 20px 22px;
  }
  h2:focus {
    outline: none;
  }
  h2 {
    margin: 0 0 4px;
    font-size: 18px;
  }
  p {
    margin: 0;
  }
  label {
    display: grid;
    gap: 4px;
  }
  label > span {
    font-size: 12px;
    font-weight: 600;
    color: var(--muted);
  }
  .choice {
    display: grid;
    gap: 6px;
  }
  .radio {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    padding: 8px 10px;
    border: 1px solid var(--line);
    border-radius: 10px;
    font-size: 14px;
    font-weight: 400;
    color: var(--text);
  }
  .radio:has(input:checked) {
    border-color: var(--accent);
    background: var(--selected);
  }
  .radio > span {
    display: grid;
    gap: 2px;
    font-size: 14px;
    font-weight: 400;
    color: var(--text);
  }
  .radio input {
    margin-top: 3px;
  }
  textarea {
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: 12px;
    word-break: break-all;
  }
  .link {
    display: flex;
    gap: 14px;
    align-items: flex-start;
  }
  .qr {
    flex: none;
    width: 168px;
    height: 168px;
    border-radius: 8px;
    overflow: hidden;
    background: #ffffff;
  }
  .qr :global(svg) {
    width: 100%;
    height: 100%;
  }
  .link-text {
    flex: 1;
    display: grid;
    gap: 6px;
    min-width: 0;
  }
  .link-text textarea {
    width: 100%;
    resize: none;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 10px;
    font-size: 12px;
  }
  .words {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 8px;
    margin: 4px 0;
    padding: 0;
    list-style: none;
    counter-reset: word;
  }
  .words li {
    counter-increment: word;
    padding: 10px 12px;
    border-radius: 10px;
    background: var(--chip);
    font-size: 17px;
    font-weight: 600;
    letter-spacing: 0.01em;
  }
  .words li::before {
    content: counter(word);
    margin-right: 8px;
    font-size: 12px;
    font-weight: 500;
    color: var(--muted);
  }
  .help {
    font-size: 12px;
    color: var(--muted);
  }
  .install-first {
    display: grid;
    gap: 6px;
    font-size: 13px;
  }
  .install-first .download {
    user-select: all;
    overflow-wrap: anywhere;
  }
  .label {
    font-size: 12px;
    font-weight: 600;
    letter-spacing: 0.02em;
    color: var(--muted);
  }
  .mono {
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: 12px;
  }
  .muted {
    color: var(--muted);
    font-weight: 400;
  }
  .status {
    color: var(--muted);
  }
  .note {
    padding: 8px 10px;
    border-radius: 8px;
    background: var(--chip);
    font-size: 13px;
  }
  .warn {
    padding: 8px 10px;
    border-radius: 8px;
    border: 1px solid var(--attention-line);
    background: var(--attention-bg);
    color: var(--attention);
    font-size: 13px;
  }
  .done {
    color: var(--success);
    font-size: 15px;
  }
  .error {
    color: var(--danger);
  }
  .buttons {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
    margin-top: 6px;
  }
  @media (max-width: 480px) {
    .link {
      flex-direction: column;
    }
    .words {
      grid-template-columns: repeat(2, 1fr);
    }
  }
</style>
