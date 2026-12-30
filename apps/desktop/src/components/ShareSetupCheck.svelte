<script lang="ts">
  // Screen 3's list: each health-check line in plain words (checkWords.ts).
  import { untrack } from "svelte";
  import { CHECK_FALLBACK, COPY_AT, PUT_BACK_BUTTON, checkWords, mixedSettingsParts, removableSettings, removeFailedText, writeCauseText } from "../lib/checkWords";
  import { KEY_ADD, KEY_CHECK_CODES, checkPassed, checkResultWords, failReasons, onlyGatewayStarting, checkShowsFailure, lineStatusWords, type CheckLine } from "../lib/shareSetup";
  import { failureFor, needsFixingFailure } from "../lib/failure";
  import FailureBox from "./FailureBox.svelte";
  import { shareSetupApi } from "../lib/shareSetupApi";

  let {
    lines,
    busy,
    onKey,
    onRecheck,
    fixTestid = "share-check-again",
    revealRemove = false,
  }: {
    lines: CheckLine[] | null;
    busy: boolean;
    onKey?: () => void;
    /** #1516: runs the check again; with it, settings OpenClaw's setup left can be removed here. */
    onRecheck?: () => Promise<unknown> | void;
    /** The test id of the failure box's button, which is the screen's "Check again". */
    fixTestid?: string;
    /**
     * C105 (#1851, Dee's condition): opened by "Show these settings", the "Remove it…"/"Remove them…" button is scrolled
     * into view when it appears, so it is never above or below the visible part of a long list.
     */
    revealRemove?: boolean;
  } = $props();

  let removeButton = $state<HTMLButtonElement>();
  // Once for this screen: a later re-check that shows the button again does not move the view again.
  let revealed = false;
  $effect(() => {
    const b = removeButton;
    if (!revealRemove || !b || revealed) return;
    revealed = true;
    b.scrollIntoView?.({ block: "nearest" });
  });

  // #1516: removing what OpenClaw's setup left (one setting or two), and putting the file back when a removal could
  // not undo itself. Each step asks in the app's own system question first (Rust); nothing changes before its yes.
  type Fix =
    | { kind: "removing" }
    | { kind: "removed" }
    | { kind: "failed"; settings: string[] }
    | { kind: "notRestored"; backup: string }
    | { kind: "restoring"; backup: string }
    | { kind: "restoreFailed"; backup: string; cause: string; copy: string }
    | { kind: "restored" };
  let fix = $state<Fix | null>(null);

  // A mixed line still offers its removable subset (the Remove button), while showing the command
  // lines for the settings Batonly cannot remove.
  const removable = $derived(
    (lines ?? [])
      .filter((l) => l.status === "fail" && l.code === "openclaw_settings_refused" && l.params?.codex_installed !== "true")
      .flatMap((l) => removableSettings(l.params)),
  );
  // Not offered while the file may not be as it was: only "Put them back" then.
  const restoreFirst = $derived(fix?.kind === "notRestored" || fix?.kind === "restoring" || fix?.kind === "restoreFailed");

  // A new check's lines clear a finished step's words.
  $effect(() => {
    void lines;
    untrack(() => {
      if (fix?.kind === "failed" || fix?.kind === "restored") fix = null;
    });
  });

  const CANCELLED = ["not_confirmed", "confirm_too_fast", "dialog_open", "confirm_wait", "confirm_timed_out"];
  function codeOf(e: unknown): string {
    return typeof e === "object" && e !== null && "code" in e ? String((e as { code: unknown }).code) : "";
  }
  function paramOf(e: unknown, k: string): string {
    const p = typeof e === "object" && e !== null && "params" in e ? (e as { params: unknown }).params : null;
    const v = typeof p === "object" && p !== null ? (p as Record<string, unknown>)[k] : undefined;
    return typeof v === "string" ? v : "";
  }

  async function remove() {
    if (busy || fix !== null && fix.kind !== "failed" && fix.kind !== "restored") return;
    const settings = removable;
    fix = { kind: "removing" };
    try {
      await shareSetupApi.removeSettings();
    } catch (e) {
      const code = codeOf(e);
      if (code === "share_defaults_not_restored") fix = { kind: "notRestored", backup: paramOf(e, "backup") };
      else if (CANCELLED.includes(code)) fix = null;
      else if (code === "share_defaults_not_removable") {
        // What the check found changed meanwhile: nothing was changed; look again.
        fix = null;
        await onRecheck?.();
      } else fix = { kind: "failed", settings };
      return;
    }
    fix = { kind: "removed" };
    await onRecheck?.();
    fix = null;
  }

  async function restore() {
    if (busy || !(fix?.kind === "notRestored" || fix?.kind === "restoreFailed")) return;
    const backup = fix.backup;
    fix = { kind: "restoring", backup };
    try {
      await shareSetupApi.restoreSettings(backup);
    } catch (e) {
      const code = codeOf(e);
      fix = CANCELLED.includes(code)
        ? { kind: "notRestored", backup }
        : { kind: "restoreFailed", backup, cause: paramOf(e, "cause"), copy: paramOf(e, "copy") };
      return;
    }
    fix = { kind: "restored" };
  }
</script>

{#if lines === null && fix?.kind === "removed"}
  <p role="status" data-testid="share-fix-removed">Removed. Checking again…</p>
{:else if lines === null}
  <p class="muted" role="status" data-testid="share-checking">{busy ? "Checking…" : "The check did not finish. Check again."}</p>
{:else if lines.length === 0}
  <p class="muted" data-testid="share-check-empty">The check gave no answer. Check again.</p>
{:else}
  <ul>
    {#each lines as l, i (i)}
      {@const mixed = l.code === "openclaw_settings_refused" ? mixedSettingsParts(l.params) : null}
      <li class={l.status} data-testid="share-check-line">
        <strong>{lineStatusWords(l)}</strong>
        {#if mixed}
          <div class="mixed" data-testid="share-check-mixed">
            <p>{mixed.first}</p>
            <p>{mixed.second}</p>
            <pre data-testid="share-check-commands">{mixed.commands}</pre>
            <p>{mixed.copy}</p>
            <p>{mixed.then}</p>
          </div>
        {:else}
          <span>{checkWords(l.code, l.params)}</span>
        {/if}
      </li>
    {/each}
  </ul>
  {#if onKey && lines.some((l) => KEY_CHECK_CODES.includes(l.code))}
    <p><button disabled={busy} onclick={onKey} data-testid="share-add-key">{KEY_ADD}</button></p>
  {/if}
  <!-- #1451: a failing check is one box: what needs fixing (the failing lines' own words, no command) and the fix. -->
  {#if checkShowsFailure(lines)}
    <FailureBox failure={onlyGatewayStarting(lines) ? failureFor("openclaw_gateway_not_answering") : needsFixingFailure(failReasons(lines), lines.filter((l) => l.status === "fail").map((l) => l.code), { undescribed: failReasons(lines).includes(CHECK_FALLBACK) })} busy={busy} onFix={onRecheck ? () => void onRecheck() : undefined} testid="share-check-failure" {fixTestid} />
  {:else}
    <p role="status" data-testid="share-check-result">
      {checkResultWords(lines)}
    </p>
  {/if}
{/if}

{#if onRecheck && restoreFirst && fix !== null && "backup" in fix}
  <p role="alert" data-testid="share-fix-not-restored">
    Batonly couldn't finish, and OpenClaw's settings may not be as they were. Batonly has a copy from before.
  </p>
  {#if fix.kind === "restoreFailed"}
    {#if writeCauseText(fix.cause)}<p data-testid="share-fix-cause">{writeCauseText(fix.cause)}</p>{/if}
    {#if fix.copy}<p data-testid="share-fix-copy">{COPY_AT}{fix.copy}</p>{/if}
  {/if}
  <p><button disabled={busy || fix.kind === "restoring"} onclick={() => void restore()} data-testid="share-fix-restore">{PUT_BACK_BUTTON}</button></p>
{:else if onRecheck && lines !== null}
  {#if fix?.kind === "restored"}<p role="status" data-testid="share-fix-restored">OpenClaw's settings are as they were.</p>{/if}
  {#if fix?.kind === "failed"}<p role="alert" data-testid="share-fix-failed">{removeFailedText(fix.settings)}</p>{/if}
  {#if removable.length > 0}
    <p>
      <button bind:this={removeButton} disabled={busy || fix?.kind === "removing" || fix?.kind === "removed"} onclick={() => void remove()} data-testid="share-fix-remove"
        >{removable.length === 1 ? "Remove it…" : "Remove them…"}</button
      >
    </p>
  {/if}
{/if}

<style>
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 8px;
  }
  li {
    display: grid;
    gap: 2px;
    padding: 10px 12px;
    border: 1px solid var(--line);
    border-radius: 8px;
    font-size: 14px;
  }
  .why {
    font-size: 14px;
  }
  li.fail strong {
    color: var(--danger);
  }
  p {
    margin: 0;
  }
  .muted {
    color: var(--muted);
    font-size: 13px;
  }
  .mixed {
    display: grid;
    gap: 4px;
  }
  .mixed pre {
    margin: 0;
    padding: 8px 10px;
    border: 1px solid var(--line);
    border-radius: 6px;
    overflow-x: auto;
    user-select: text;
  }
</style>
