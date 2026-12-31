<script lang="ts">
  // C44 follow-up, updated 31 Dec 2026 (Sam's words): the one warning for a
  // personal-subscription sign-in, with the tick box. "Use an API key instead" and
  // "Continue" are unchanged; Continue waits for the tick. No rules link.
  import {
    SUBSCRIPTION_WARNING_TICK,
    SUBSCRIPTION_WARNING_TITLE,
    SUBSCRIPTION_WARNING_CONTINUE,
    SUBSCRIPTION_WARNING_USE_KEY,
    subscriptionWarningText,
  } from "../lib/subscriptionWarning";

  let {
    providers,
    busy,
    onContinue,
    onUseKey,
  }: { providers: string[]; busy: boolean; onContinue: () => void; onUseKey: () => void } = $props();

  let ticked = $state(false);
  // A new list of providers is a new question: the tick starts clear.
  $effect(() => {
    void providers;
    ticked = false;
  });
</script>

<section aria-labelledby="sub-warning-title" data-testid="sub-warning">
  <h3 id="sub-warning-title">{SUBSCRIPTION_WARNING_TITLE}</h3>
  <p data-testid="sub-warning-text">{subscriptionWarningText(providers)}</p>
  <label class="tick">
    <input type="checkbox" bind:checked={ticked} disabled={busy} data-testid="sub-warning-tick" />
    <span>{SUBSCRIPTION_WARNING_TICK}</span>
  </label>
  <div class="row-end">
    <button disabled={busy} onclick={onUseKey} data-testid="sub-warning-use-key">{SUBSCRIPTION_WARNING_USE_KEY}</button>
    <button
      class="primary"
      disabled={busy || !ticked}
      onclick={() => {
        if (ticked && !busy) onContinue();
      }}
      data-testid="sub-warning-continue">{SUBSCRIPTION_WARNING_CONTINUE}</button>
  </div>
</section>

<style>
  section {
    display: grid;
    gap: 10px;
  }
  h3,
  p {
    margin: 0;
  }
  .tick {
    display: flex;
    align-items: flex-start;
    gap: 8px;
    font-size: 14px;
  }
  .row-end {
    display: flex;
    gap: 8px;
    justify-content: flex-end;
  }
</style>
