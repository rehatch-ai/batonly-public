<script lang="ts">
  // Settings: the switch for usage counts, "Reset my install id", and
  // "What was sent" (the last events, exactly as sent, kept on this computer).
  import { onMount } from "svelte";
  import { api, type VitalsStatus } from "../lib/api";
  import {
    VITALS_RESET,
    VITALS_SENT_NONE,
    VITALS_SENT_NOTE,
    VITALS_SENT_TITLE,
    VITALS_SETTING_OFF,
    VITALS_SETTING_ON,
    VITALS_SETTING_TITLE,
    sentLine,
    vitalsFailed,
  } from "../lib/vitals";

  let status = $state<VitalsStatus | null>(null);
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function run(f: () => Promise<VitalsStatus>) {
    if (busy) return;
    busy = true;
    error = null;
    try {
      status = await f();
    } catch {
      // Read what the app now holds: a no that could not be written keeps sending off.
      try {
        status = await api.vitalsStatus();
      } catch {
        // Keep what was shown.
      }
      error = vitalsFailed(status?.enabled ?? false);
    } finally {
      busy = false;
    }
  }

  // A first look that fails says nothing: the switch stays off until it can be read.
  onMount(() => {
    void (async () => {
      try {
        status = await api.vitalsStatus();
      } catch {
        // Not shown.
      }
    })();
  });
</script>

<h3 id="vitals-setting-title">{VITALS_SETTING_TITLE}</h3>
<p class="row">
  <label class="switch">
    <input
      type="checkbox"
      aria-labelledby="vitals-setting-title"
      aria-describedby="vitals-state"
      checked={status?.enabled ?? false}
      disabled={busy || status === null}
      onchange={(e) => void run(() => api.vitalsSet((e.currentTarget as HTMLInputElement).checked))}
      data-testid="vitals-switch" />
    <span id="vitals-state" data-testid="vitals-state">{status?.enabled ? VITALS_SETTING_ON : VITALS_SETTING_OFF}</span>
  </label>
</p>
{#if status?.enabled}
  <p class="row">
    <button disabled={busy} onclick={() => void run(() => api.vitalsResetId())} data-testid="vitals-reset">{VITALS_RESET}</button>
  </p>
{/if}
{#if error}<p class="attention" role="alert" data-testid="vitals-setting-error">{error}</p>{/if}
{#if status}
  <details data-testid="vitals-sent">
    <summary>{VITALS_SENT_TITLE}</summary>
    <p class="muted">{VITALS_SENT_NOTE}</p>
    {#if status.sent.length === 0}
      <p class="muted" data-testid="vitals-sent-none">{VITALS_SENT_NONE}</p>
    {:else}
      <ul>
        {#each [...status.sent].reverse() as r, i (i)}<li data-testid="vitals-sent-row">{sentLine(r)}</li>{/each}
      </ul>
    {/if}
  </details>
{/if}

<style>
  .switch {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  ul {
    margin: 6px 0 0;
    padding-left: 18px;
    font-size: 12px;
    font-family: ui-monospace, monospace;
    max-height: 160px;
    max-width: 100%;
    overflow: auto;
    overflow-wrap: anywhere;
  }
</style>
