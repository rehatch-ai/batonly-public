<script lang="ts">
  import { api } from "../lib/api";
  import { asIpcError } from "../lib/billing";

  // A failed open says where the terms are, from the Rust side's own
  // address. The parent shows `error`, outside any status line.
  let { error = $bindable(null) }: { error?: string | null } = $props();

  // One open at a time: repeat presses while the browser starts do nothing.
  let opening = false;
  async function open() {
    if (opening) return;
    opening = true;
    error = null;
    try {
      await api.openBetaTerms();
    } catch (e) {
      const url = asIpcError(e).params.url;
      error = `Couldn't open your browser. Go to ${typeof url === "string" ? url : "batonly.ai"} yourself.`;
    } finally {
      opening = false;
    }
  }
</script>

<!-- W5: shown in Settings > About (the first-run screen is TermsScreen, D4).
     The terms open in the browser through a fixed-address command (open_beta_terms). -->
<span class="age-terms" data-testid="age-terms">
  <button type="button" class="link" onclick={open}>Beta terms</button>
</span>

<style>
  .link {
    padding: 0;
    border: 0;
    background: none;
    color: inherit;
    font: inherit;
    text-decoration: underline;
    cursor: pointer;
  }
</style>
