<script lang="ts">
  import { api } from "../lib/api";
  import { asIpcError } from "../lib/billing";
  import TermsSharing from "./TermsSharing.svelte";

  // D4: the first screen, until the person ticks the box and presses
  // Continue. `version` comes from the Rust side (terms.rs); a new version
  // shows this screen again. The answer is kept on this computer only.
  // The tick sentence is the one in the legal text (05, first-run screen).
  let { version }: { version: string } = $props();

  let ticked = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let linkError = $state<string | null>(null);

  // One open at a time: repeat presses while the browser starts do nothing.
  let opening = false;
  async function open(page: () => Promise<void>) {
    if (opening) return;
    opening = true;
    linkError = null;
    try {
      await page();
    } catch (e) {
      const url = asIpcError(e).params.url;
      linkError = `Couldn't open your browser. Go to ${typeof url === "string" ? url : "batonly.ai"} yourself.`;
    } finally {
      opening = false;
    }
  }

  async function cont() {
    if (!ticked || saving) return;
    saving = true;
    error = null;
    try {
      // On success the app restarts to start itself; this screen just waits.
      await api.acceptTerms(version);
    } catch (e) {
      error =
        asIpcError(e).code === "terms_version_mismatch"
          ? "These terms have changed. Close Batonly and open it again."
          : "Couldn't save your choice on this computer. Try again.";
      saving = false;
    }
  }
</script>

<main class="terms" data-testid="terms-screen">
  <h1>Before you start</h1>
  <div class="tick">
    <input id="terms-box" type="checkbox" bind:checked={ticked} disabled={saving} aria-labelledby="terms-a terms-link terms-b" />
    <span>
      <label id="terms-a" for="terms-box">I accept the </label>
      <button id="terms-link" type="button" class="link" onclick={() => open(api.openBetaTerms)}>Beta Terms</button><label
        id="terms-b"
        for="terms-box">.</label>
    </span>
  </div>
  <p>
    <button type="button" class="link" onclick={() => open(api.openPrivacyNotice)}>Privacy notice</button>
  </p>
  {#if linkError}<p class="error" role="alert">{linkError}</p>{/if}
  <button class="primary" onclick={cont} disabled={!ticked || saving}>{saving ? "Starting…" : "Continue"}</button>
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  <TermsSharing />
</main>

<style>
  .terms {
    max-width: 560px;
    margin: 12vh auto 0;
    padding: 0 16px;
  }
  .tick {
    display: flex;
    gap: 10px;
    align-items: flex-start;
    margin: 16px 0;
  }
  .tick input {
    margin-top: 3px;
  }
  .link {
    padding: 0;
    border: 0;
    background: none;
    color: inherit;
    font: inherit;
    text-decoration: underline;
    cursor: pointer;
  }
  .error {
    color: var(--danger);
  }
</style>
