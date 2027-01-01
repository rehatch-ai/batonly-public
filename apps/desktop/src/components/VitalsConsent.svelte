<script lang="ts">
  import { escapeCloses } from "../lib/sheet";
  // The one question, asked once (G22b #1228): the exact list of what is sent,
  // then yes or no. Closing it with Escape answers nothing: it asks again next
  // time. A no is final until the person turns it on in Settings.
  import { onMount } from "svelte";
  import { api } from "../lib/api";
  import {
    VITALS_CONSENT_FAILED,
    VITALS_IP,
    VITALS_INTRO,
    VITALS_NEVER,
    VITALS_NEVER_HEADING,
    VITALS_NO,
    VITALS_NOTICE,
    VITALS_SENT_HEADING,
    VITALS_SENT_LIST,
    VITALS_TITLE,
    VITALS_WHAT_IS_SENT,
    VITALS_YES,
  } from "../lib/vitals";

  let { onDone }: { onDone: () => void } = $props();

  let dialog: HTMLDialogElement;
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function answer(on: boolean) {
    if (busy) return;
    busy = true;
    error = null;
    try {
      await api.vitalsSet(on);
      dialog.close();
    } catch {
      error = VITALS_CONSENT_FAILED;
      busy = false;
    }
  }

  onMount(() => dialog.showModal());
</script>

<dialog class="sheet" onkeydown={escapeCloses} bind:this={dialog} onclose={onDone} aria-labelledby="vitals-title" data-testid="vitals-consent">
  <div class="body">
    <h2 id="vitals-title">{VITALS_TITLE}</h2>
    <p>{VITALS_INTRO}</p>
    <details data-testid="vitals-what-is-sent">
      <summary>{VITALS_WHAT_IS_SENT}</summary>
      <p><strong>{VITALS_SENT_HEADING}</strong></p>
      <ul data-testid="vitals-list">
        {#each VITALS_SENT_LIST as line (line)}<li>{line}</li>{/each}
      </ul>
      <p data-testid="vitals-never"><strong>{VITALS_NEVER_HEADING}</strong> {VITALS_NEVER}</p>
      <p data-testid="vitals-ip">{VITALS_IP}</p>
      <p><button type="button" class="link" onclick={() => void api.openPrivacyNotice().catch(() => {})} data-testid="vitals-notice">{VITALS_NOTICE}</button></p>
    </details>
    {#if error}<p class="error" role="alert" data-testid="vitals-error">{error}</p>{/if}
    <div class="row-end">
      <button disabled={busy} onclick={() => void answer(false)} data-testid="vitals-no">{VITALS_NO}</button>
      <button class="primary" disabled={busy} onclick={() => void answer(true)} data-testid="vitals-yes">{VITALS_YES}</button>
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
    gap: 10px;
    padding: 20px 22px;
    font-size: 14px;
  }
  h2,
  p {
    margin: 0;
  }
  h2 {
    font-size: 18px;
  }
  summary {
    cursor: pointer;
    width: fit-content;
    text-decoration: underline;
  }
  /* The paragraphs and list inside "What is sent" keep the body's spacing when open. */
  details > * + * {
    margin-top: 10px;
  }
  ul {
    margin: 0;
    padding-left: 20px;
    display: grid;
    gap: 6px;
  }
  .error {
    color: var(--danger);
    font-size: 13px;
  }
  .row-end {
    display: flex;
    gap: 8px;
    justify-content: flex-end;
    flex-wrap: wrap;
  }
</style>
