<script lang="ts">
  import { escapeCloses } from "../lib/sheet";
  import { onMount, untrack } from "svelte";
  import { api } from "../lib/api";
  import { clearDraftsOfDevices } from "../lib/resend";
  import { quotedDevice, sharedNames, shortId } from "../lib/format";
  import { oldCode, running, shownDate, unverifiedText } from "../lib/reverify";
  import { CANCEL, FINISH_REMOVING, REMOVE, removeBox, UNFINISHED } from "../lib/friendsAgentWords";
  import { fresh, keepRows, pause, type Row } from "../lib/steady";
  import { keyChangeNotices } from "../lib/ownRotation";
  import { deviceShareLine } from "../lib/pairingWords";
  import TeamsCard from "./TeamsCard.svelte";
  import type { AgentSummary, PeerView, ReverifyView, RotationState } from "../lib/types";

  let {
    peers,
    agents = null,
    reverifies = [],
    keyChange = null,
    onRecheck = () => {},
    onClose,
  }: {
    peers: PeerView[];
    /** The agents shared with this computer as last read; null while not read or after a failed read (#1341). */
    agents?: AgentSummary[] | null;
    /** Re-checks of safety words, running or just ended: a row says when its device has one going. */
    reverifies?: ReverifyView[];
    /** This computer's own key change and the old-key notices: a line says so while one is unfinished or not dismissed. */
    keyChange?: RotationState | null;
    /** Compare fresh safety words with a device: opens its re-check, starting one if none is running. */
    onRecheck?: (p: PeerView) => void;
    onClose: () => void;
  } = $props();

  let dialog: HTMLDialogElement;
  let busy = $state<string | null>(null);
  // The device whose Unpair (or "don't match") waits for a second click.
  let confirming = $state<string | null>(null);
  let failed = $state<Record<string, string>>({});
  // C97 (#1812): after a Remove, its line above the list until the dialog closes; `unfinished` while a file in use
  // keeps the erasing from finishing (Dee's line, with "Finish removing").
  let removedLine = $state<string | null>(null);
  let unfinished = $state(false);

  // Safety words that changed or need a re-check first: they need the
  // user. That order is taken once, when the dialog opens. After that a
  // row keeps its place whatever happens to its device, and a new one goes to the end, so a
  // button is never replaced by another device's under the pointer.
  const order: Record<PeerView["status"], number> = {
    safety_code_changed: 0,
    unverified: 1,
    unpair_unconfirmed: 2,
    unpaired_by_peer: 3,
    paired: 4,
  };
  let rows = $state<Row<PeerView>[]>([]);
  let first = true;
  // The buttons pause when the dialog opens and whenever a row that is
  // shown changes or goes (what comes after it moves then), or an action's
  // outcome comes back.
  let settling = $state(true);
  const settle = pause((p) => (settling = p));
  // A row that just appeared at the end moves no other row: only its own
  // buttons pause, and a press half given on another row stands.
  let justAdded = $state(new Set<string>());
  const added = fresh((keys) => (justAdded = keys));
  // A row is its device, whatever its status: it is told apart by the
  // device ID alone. What a row shows (the device as it is now, and
  // whether the shared-name warning is on it): when that changes, the
  // row's height may, and what comes after it moves.
  let lastShown: string[] = [];
  $effect(() => {
    const list = peers;
    // A re-check starting or ending changes what its row says and offers.
    const going = new Set(reverifies.filter((v) => running(v)).map((v) => v.device_id));
    untrack(() => {
      const start = first ? [...list].sort((a, b) => order[a.status] - order[b.status]) : list;
      if (list.length > 0) first = false;
      // A device that is gone (unpaired, its notice dismissed) leaves the list.
      const kept = keepRows(rows, start, (p) => p.device_id).rows;
      // A device whose key changed takes the place of the key it replaces.
      const placed = kept.map((r) =>
        r.gone ? (kept.find((n) => !n.gone && n.item.replaces === r.item.device_id) ?? r) : r,
      );
      rows = placed.filter((r, i) => !r.gone && placed.indexOf(r) === i);
      const clash = sharedNames(list.map((p) => ({ id: p.device_id, name: p.name })));
      const shown = rows.map((r) => JSON.stringify([r.item, clash.has(r.item.device_id), going.has(r.item.device_id)]));
      const keptAsWas = lastShown.every((k, i) => shown[i] === k);
      if (!keptAsWas) {
        confirming = null;
        settle.touch();
      } else {
        added.add(rows.slice(lastShown.length).map((r) => r.item.device_id));
      }
      lastShown = shown;
    });
  });
  // Names are chosen on the other device, so two can be the same.
  const sameName = $derived(sharedNames(peers.map((p) => ({ id: p.device_id, name: p.name }))));

  onMount(() => {
    dialog.showModal();
    settle.touch();
    return () => {
      settle.stop();
      added.stop();
    };
  });

  async function run(p: PeerView, action: (id: string) => Promise<unknown>, unpairs = action === api.unpair) {
    busy = p.device_id;
    delete failed[p.device_id];
    try {
      await action(p.device_id);
      // A unpaired it: what A wrote for its agents and didn't send goes too
      // (for a device whose key changed, under the old key as well).
      if (unpairs) clearDraftsOfDevices(p.replaces ? [p.device_id, p.replaces] : [p.device_id]);
      confirming = null;
    } catch (e) {
      failed[p.device_id] = String(e);
    } finally {
      busy = null;
      // The row shows an error now, or is about to change or go.
      settle.touch();
    }
  }

  /** Remove (C97 #1812): the same action as "Remove Sam's agent…" on the friend's page in the app, for every pair:
   *  unpair and erase what this computer kept of it (`friend_agent_remove`). */
  async function remove(p: PeerView) {
    const line = removeBox(p).afterwards;
    await run(
      p,
      async (id) => {
        unfinished = await api.friendAgentRemove(id);
      },
      true,
    );
    if (!failed[p.device_id]) removedLine = line;
  }

  async function finishRemoving() {
    busy = "finish";
    try {
      unfinished = await api.friendAgentFinishRemoving();
    } catch {
      // Still unfinished: the line stays, with its button.
    } finally {
      busy = null;
    }
  }

  // A name is the other device's word: always shown as Device “…”.
  function label(p: PeerView): string {
    return quotedDevice(p.name);
  }
  const rechecking = $derived(new Set(reverifies.filter((v) => running(v)).map((v) => v.device_id)));
</script>

{#snippet recheck(p: PeerView, paused: boolean, primary: boolean)}
  <button
    class={primary ? "primary" : ""}
    onclick={() => onRecheck(p)}
    disabled={busy !== null || paused}
    data-testid="recheck"
    title="Compare fresh safety words with the other person, side by side or on a call">
    {rechecking.has(p.device_id) ? "Open re-check…" : "Re-check safety words…"}
  </button>
{/snippet}

{#snippet unpairing(p: PeerView, paused: boolean)}
  <!-- C97 (#1812), Dee's words (16 Dec): the same box as "Remove Sam's agent…" on the friend's page in the app. A name
       shows only when it came with an invite link the person opened (joined_by_link); an own device has its own form. -->
  {@const box = removeBox(p)}
  <p class="note" data-testid="remove-box">
    <strong>{box.title}</strong>
    {box.text}
  </p>
  <div class="row-end">
    <button onclick={() => (confirming = null)} disabled={busy !== null}>{CANCEL}</button>
    <button class="danger" onclick={() => remove(p)} disabled={busy !== null || paused}>{REMOVE}</button>
  </div>
{/snippet}

<dialog class="sheet" onkeydown={escapeCloses} bind:this={dialog} onclose={onClose} oncancel={(e) => { if (busy !== null) e.preventDefault(); }} aria-labelledby="peers-title">
  <div class="body">
    <h2 id="peers-title">Paired devices</h2>
    {#if unfinished}
      <p class="attention" role="status" data-testid="remove-unfinished">
        {UNFINISHED} <button onclick={finishRemoving} disabled={busy !== null}>{FINISH_REMOVING}</button>
      </p>
    {:else if removedLine}
      <p class="attention" role="status" data-testid="removed-line">{removedLine}</p>
    {/if}
    {#each keyChangeNotices(keyChange) as line (line)}
      <p class="attention" role="status" data-testid="key-change-note">{line}</p>
    {/each}

    <TeamsCard {peers} />

    {#if rows.length === 0}
      <p class="muted">No paired devices. Pair a device to see its agents.</p>
    {/if}

    {#each rows as row (row.item.device_id)}
      {@const p = row.item}
      {@const paused = settling || justAdded.has(p.device_id)}
      {@const shares = deviceShareLine(p, agents)}
      <article class="item {p.status}" data-device={p.device_id}>
        <header>
          <strong class="device-name"><bdi>{label(p)}</bdi></strong>
          <span class="mono muted" title={p.device_id}>{shortId(p.device_id)}</span>
          {#if p.relay_host}<span class="muted">on {p.relay_host}</span>{/if}
        </header>
        {#if shares}<p class="muted" data-testid="device-shares">{shares}</p>{/if}
        {#if sameName.has(p.device_id)}
          <p class="warn" role="status" data-testid="name-shared">
            Another paired device uses the same name. Names are chosen on the other device: tell them apart by the ID
            next to the name and by the safety words.
          </p>
        {/if}

        {#if p.key_invalid && p.status !== "unpaired_by_peer" && p.status !== "unpair_unconfirmed"}
          <!-- Its pinned key can't be used: no re-check can help (nothing can be sealed to it). The way on is to
               unpair and pair again, unless it sends a newer key, which clears this by itself. -->
          <p class="warn" role="alert" data-testid="key-invalid">
            <strong class="badge" data-testid="key-invalid-badge">Needs pairing again</strong>
            This device's key can't be used, so Batonly won't send it anything or accept cards from it. It clears by itself
            if the device sends a newer key; otherwise, remove the device and pair again.
          </p>
          {#if failed[p.device_id]}<p class="warn" role="alert">{failed[p.device_id]}</p>{/if}
          {#if confirming === p.device_id}
            {@render unpairing(p, paused)}
          {:else}
            <div class="row-end">
              <button class="primary" onclick={() => (confirming = p.device_id)} disabled={busy !== null || paused}
                >Remove…</button
              >
            </div>
          {/if}
        {:else if p.status === "safety_code_changed"}
          <p class="warn" role="alert">
            <strong>Safety words changed.</strong> <bdi>{label(p)}</bdi> says it switched to a new key. That happens
            after a suspected theft of its old key, and a thief holding the old key could send the same message. Batonly
            won't send anything to this device until you compare fresh safety words with the other person, side by side or
            on a call, and they match.
          </p>
          <p class="note" data-testid="key-change-not-them">
            If its owner didn't just change its key, or no safety words appear even after they answer your re-check, it
            isn't them: choose “Don't match” if words are showing, otherwise “Not them.”
          </p>
          <p class="muted">
            Cards already on their way were ended. Its agents stay marked as needing a re-check until one matches.
          </p>
          {#if failed[p.device_id]}<p class="warn" role="alert">{failed[p.device_id]}</p>{/if}
          {#if confirming === p.device_id}
            <p class="note">
              Forget the new key? This removes the device, and you would have to pair again to use its agents.
            </p>
            <div class="row-end">
              <button onclick={() => (confirming = null)} disabled={busy !== null}>Back</button>
              <button class="danger" onclick={() => run(p, api.unpair)} disabled={busy !== null || paused}>Forget it</button>
            </div>
          {:else}
            <div class="row-end">
              <button onclick={() => (confirming = p.device_id)} disabled={busy !== null || paused}>
                Not them: forget it…
              </button>
              {@render recheck(p, paused, true)}
            </div>
          {/if}
        {:else if p.status === "unverified"}
          <p class="warn" role="alert" data-testid="needs-recheck">
            <strong>Needs re-check.</strong> {unverifiedText()}
          </p>
          <p class="muted">
            {#if shownDate(p.verified_at)}Safety words last matched {shownDate(p.verified_at)} ·{" "}{/if}paired
            {shownDate(p.paired_at) ?? "earlier"}. Cards already in progress continue.
          </p>
          {#if failed[p.device_id]}<p class="warn" role="alert">{failed[p.device_id]}</p>{/if}
          {#if confirming === p.device_id}
            {@render unpairing(p, paused)}
          {:else}
            <div class="row-end">
              <button onclick={() => (confirming = p.device_id)} disabled={busy !== null || paused}>Remove…</button>
              {@render recheck(p, paused, true)}
            </div>
          {/if}
        {:else if p.status === "unpair_unconfirmed"}
          <p class="note" role="status">
            Couldn't remove <bdi>{label(p)}</bdi>. That usually means it already removed this computer. If it still lists
            this computer, remove it there.
          </p>
          {#if failed[p.device_id]}<p class="warn" role="alert">{failed[p.device_id]}</p>{/if}
          <div class="row-end">
            <button onclick={() => run(p, api.dismissPeerNotice)} disabled={busy !== null || paused}>Dismiss</button>
          </div>
        {:else if p.status === "unpaired_by_peer"}
          <p class="note" role="status">
            <bdi>{label(p)}</bdi> removed this computer. Its open cards were ended; results that already arrived are kept.
            To work with it again, pair again.
          </p>
          {#if failed[p.device_id]}<p class="warn" role="alert">{failed[p.device_id]}</p>{/if}
          <div class="row-end">
            <button onclick={() => run(p, api.dismissPeerNotice)} disabled={busy !== null || paused}>Dismiss</button>
          </div>
        {:else if p.joined_by_link === true && p.safety_code_verified !== true}
          <p class="muted" data-testid="joined-by-link">
            Let in on an invite link. No safety words were compared.
          </p>
          {#if failed[p.device_id]}<p class="warn" role="alert">{failed[p.device_id]}</p>{/if}
          {#if confirming === p.device_id}
            {@render unpairing(p, paused)}
          {:else}
            <div class="row-end">
              <button onclick={() => (confirming = p.device_id)} disabled={busy !== null || paused}>Remove…</button>
            </div>
          {/if}
        {:else}
          <p class="muted">
            Safety words <span class="words">{p.safety_code}</span>
            {#if shownDate(p.verified_at)}· matched {shownDate(p.verified_at)}{/if}
            · paired {shownDate(p.paired_at) ?? "earlier"}
          </p>
          {#if oldCode(p)}
            <p class="note old" role="status" data-testid="old-code">
              These safety words are from an older version. Re-check them when you are next with the other person or on a
              call. Nothing is paused meanwhile.
            </p>
          {/if}
          {#if failed[p.device_id]}<p class="warn" role="alert">{failed[p.device_id]}</p>{/if}
          {#if confirming === p.device_id}
            {@render unpairing(p, paused)}
          {:else}
            <div class="row-end">
              <button onclick={() => (confirming = p.device_id)} disabled={busy !== null || paused}>Remove…</button>
              {@render recheck(p, paused, false)}
            </div>
          {/if}
        {/if}
      </article>
    {/each}

    <div class="row-end">
      <button onclick={() => dialog.close()}>Close</button>
    </div>
  </div>
</dialog>

<style>
  /* The other device's own name, set apart from the app's words. */
  .device-name {
    font-style: italic;
  }
  .badge {
    display: inline-block;
    margin-right: 6px;
    padding: 0 6px;
    border: 1px solid currentColor;
    border-radius: 6px;
    font-size: 12px;
  }
  dialog {
    width: min(620px, 92vw);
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
  h2 {
    margin: 0;
    font-size: 18px;
  }
  p {
    margin: 0;
  }
  .muted {
    color: var(--muted);
    font-size: 13px;
  }
  .mono {
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: 12px;
  }
  .warn {
    color: var(--attention);
    font-size: 13px;
  }
  .note {
    font-size: 13px;
  }
  .item {
    display: grid;
    gap: 8px;
    padding: 12px 14px;
    border: 1px solid var(--line);
    border-radius: 10px;
  }
  .item.unverified,
  .item.safety_code_changed {
    border-color: var(--attention-line);
    background: var(--attention-bg);
  }
  .item header {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    align-items: baseline;
  }
  .note.old {
    padding: 8px 10px;
    border-radius: 8px;
    background: var(--chip);
  }
  .words {
    font-weight: 600;
    color: var(--text);
  }
  .row-end {
    display: flex;
    gap: 8px;
    justify-content: flex-end;
  }
  button.danger {
    border-color: var(--danger);
    color: var(--danger);
  }
</style>
