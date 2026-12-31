<script lang="ts">
  // "Use a friend's agent" (C53, #1454): before the first link, one field; once an owner let this app in, the
  // friend's page's own list and card table for that owner (lib/friendPage.ts on lib/friendChannel.ts). Dee's words
  // (lib/friendsAgentWords.ts). Names and everything an owner sent are text only.
  import { onDestroy, onMount } from "svelte";
  import { api } from "../lib/api";
  import { openFriendChannel } from "../lib/friendChannel";
  import { mountFriendPage } from "../lib/friendPage";
  import { onePassPerCard } from "../lib/onePass";
  import {
    CANCEL,
    endingOf,
    FIELD_LABEL,
    FINISH_REMOVING,
    OPEN,
    OPENING,
    PASTE_ANOTHER,
    REMOVE,
    removeBox,
    removeLink,
    UNDER_FIELD,
    UNFINISHED,
  } from "../lib/friendsAgentWords";
  import type { AgentSummary, InviteJoinView, PeerView, Removal } from "../lib/types";

  /** A six-word link: the six-word screen (C15) opens with it. */
  let { onSixWords }: { onSixWords: (link: string) => void } = $props();

  let agents = $state<AgentSummary[]>([]);
  let peers = $state<PeerView[]>([]);
  let joins = $state<InviteJoinView[]>([]);
  let removals = $state<Removal[]>([]);
  let read = $state(false);

  let text = $state("");
  let under = $state<string | null>(null); // the line under the field (a refusal), gone at the next change
  let pasted = $state<string | null>(null); // the link last opened, for "Use it here"
  let joining = $state<string | null>(null); // the owner whose answer is awaited
  let slow = $state(false); // a second passed: "Opening your friend's agent…"
  let slowTimer: ReturnType<typeof setTimeout> | null = null;
  let removedLine = $state<string | null>(null); // set after Remove: the line above the field (C97: the box's own)
  let confirming = $state(false);
  let busy = $state(false);

  /** The owner shown: one the app is paired with that lends an agent here. */
  const owner = $derived.by(() => {
    const ids = new Set(agents.map((a) => a.key.split("/")[0]));
    // The newest attempt that joined first, else any owner that lends an agent.
    const joined = joins.find((j) => j.state === "joined" && ids.has(j.owner));
    const id = joined?.owner ?? [...ids][0];
    if (!id) return null;
    const peer = peers.find((p) => p.device_id === id) ?? null;
    return { id, name: peer?.name ?? joined?.name ?? null, peer };
  });
  /** The pair as the Remove box reads it (C97: one name rule, `joined_by_link`). */
  function pairOf(o: { name: string | null; peer: PeerView | null }) {
    return o.peer ?? { name: o.name, joined_by_link: false };
  }
  /** How the newest attempt ended (only the newest: an older ending never hides a link waiting now). */
  const ended = $derived.by(() => {
    const j = joins[0];
    return j && j.state === "ended" && j.code ? { join: j, words: endingOf(j.code, j.name) } : null;
  });
  const unfinished = $derived(removals.some((r) => r.unfinished));

  async function refresh() {
    try {
      const [readAgents, readPeers, readJoins, readRemovals] = await Promise.all([
        api.agents(),
        api.peers(),
        api.inviteJoins(),
        api.friendAgentRemovals(),
      ]);
      agents = readAgents ?? [];
      peers = readPeers ?? [];
      joins = readJoins ?? [];
      removals = readRemovals ?? [];
      read = true;
      // Joined: "Opening…" stays until its agent shows (the page mounts then); ended: the ending shows.
      const j = joins.find((x) => x.owner === joining);
      if (joining && (!j || j.state === "ended")) stopJoining();
    } catch {
      // The warnings banner says what is wrong with the connection.
    }
  }

  function stopJoining() {
    joining = null;
    slow = false;
    if (slowTimer) clearTimeout(slowTimer);
    slowTimer = null;
  }

  async function open() {
    const link = text.trim();
    if (!link || busy) return;
    busy = true;
    under = null;
    removedLine = null;
    try {
      const v = await api.inviteJoin(link);
      pasted = link;
      if (v.code === "invite.six_word_link") {
        onSixWords(link);
      } else if (v.state === "ended" && v.code && UNDER_FIELD[v.code]) {
        under = UNDER_FIELD[v.code]!;
      } else if (v.state === "waiting") {
        joining = v.owner;
        slow = false;
        if (slowTimer) clearTimeout(slowTimer);
        // Nothing for the first second, then one grey line (Dee).
        slowTimer = setTimeout(() => (slow = true), 1000);
      }
      await refresh();
    } catch {
      // Nothing was opened (the app's own trouble, not the link's): the banner says what is wrong.
    } finally {
      busy = false;
    }
  }

  /** "Paste another link": the field again, the ended attempt forgotten. */
  async function pasteAnother(j: InviteJoinView) {
    await api.inviteDismiss(j.owner).catch(() => {});
    text = "";
    under = null;
    await refresh();
  }

  /** "Use it here" (C14): the same link asks again. */
  async function useItHere() {
    if (!pasted) return;
    text = pasted;
    await open();
  }

  async function remove() {
    const o = owner;
    if (!o || busy) return;
    busy = true;
    try {
      await api.friendAgentRemove(o.id);
      removedLine = removeBox(pairOf(o)).afterwards;
      confirming = false;
      text = "";
      await api.inviteDismiss(o.id).catch(() => {});
      await refresh();
    } catch {
      // Nothing was changed: the box stays.
    } finally {
      busy = false;
    }
  }

  async function finishRemoving() {
    if (busy) return;
    busy = true;
    try {
      await api.friendAgentFinishRemoving();
      await refresh();
    } catch {
      // Still unfinished: the line stays, with its button.
    } finally {
      busy = false;
    }
  }

  // The page, mounted for the owner shown; again when the owner changes.
  let pageRoot = $state<HTMLElement | null>(null);
  let mounted: { id: string; stop: () => void } | null = null;
  $effect(() => {
    const o = owner;
    const root = pageRoot;
    if (mounted && (!o || !root || mounted.id !== o.id)) {
      mounted.stop();
      mounted = null;
      confirming = false;
    }
    if (o && root && !mounted) {
      const channel = onePassPerCard(openFriendChannel({ owner: o.id, ownerName: o.name }));
      const page = mountFriendPage(root, {
        ownerName: o.name,
        sixWordPair: o.peer ? o.peer.joined_by_link !== true : false,
        channel,
      });
      mounted = { id: o.id, stop: page.stop };
      stopJoining();
    }
  });

  const unlisten: Array<() => void> = [];
  onMount(() => {
    void refresh();
    void api.onAgentsChanged(() => void refresh()).then((u) => unlisten.push(u));
    void api.onPeersChanged(() => void refresh()).then((u) => unlisten.push(u));
  });
  onDestroy(() => {
    for (const u of unlisten) u();
    mounted?.stop();
    mounted = null;
    if (slowTimer) clearTimeout(slowTimer);
  });
</script>

<section class="friends-agent" data-testid="friends-agent">
  {#if unfinished}
    <p class="line" role="status" data-testid="remove-unfinished">
      <span>{UNFINISHED}</span>
      <button onclick={finishRemoving} disabled={busy}>{FINISH_REMOVING}</button>
    </p>
  {/if}
  {#if owner}
    <div class="page" bind:this={pageRoot}></div>
    <p class="remove-link">
      <button class="link" onclick={() => (confirming = true)} disabled={busy} data-testid="remove-link">
        {removeLink(pairOf(owner))}
      </button>
    </p>
    {#if confirming}
      {@const box = removeBox(pairOf(owner))}
      <div class="note" role="dialog" aria-modal="false" aria-label={box.title} data-testid="remove-box">
        <strong>{box.title}</strong>
        <p>{box.text}</p>
        <div class="row-end">
          <button onclick={() => (confirming = false)} disabled={busy}>{CANCEL}</button>
          <button class="danger" onclick={remove} disabled={busy}>{REMOVE}</button>
        </div>
      </div>
    {/if}
  {:else if read}
    {#if removedLine !== null}
      <p class="line" role="status" data-testid="removed-line">{removedLine}</p>
    {/if}
    {#if ended && !joining && ended.words}
      <div class="ending" data-testid="link-ending">
        {#if ended.words.title}<h2>{ended.words.title}</h2>{/if}
        {#if ended.words.text}<p>{ended.words.text}</p>{/if}
        {#if ended.words.button === "Use it here" && pasted}
          <button class="primary" onclick={useItHere} disabled={busy}>{ended.words.button}</button>
        {/if}
        {#if ended.words.pasteAnother}
          <button onclick={() => pasteAnother(ended.join)} disabled={busy}>{PASTE_ANOTHER}</button>
        {/if}
      </div>
    {/if}
    {#if !ended?.words?.pasteAnother || joining}
      <form
        class="field"
        onsubmit={(e) => {
          e.preventDefault();
          void open();
        }}>
        <label for="invite-link">{FIELD_LABEL}</label>
        <div class="row">
          <input
            id="invite-link"
            type="text"
            autocomplete="off"
            spellcheck="false"
            bind:value={text}
            oninput={() => (under = null)}
            data-testid="invite-field" />
          <button class="primary" type="submit" disabled={text.trim() === "" || busy}>{OPEN}</button>
        </div>
        {#if under}<p class="under" role="status" data-testid="under-field">{under}</p>{/if}
        {#if joining && slow}<p class="under grey" role="status" data-testid="opening">{OPENING}</p>{/if}
      </form>
    {/if}
  {/if}
</section>

<style>
  .friends-agent {
    flex: 1;
    overflow: auto;
    padding: 1rem;
  }
  /* The app already shows its own Batonly mark in the top bar: the web page's wordmark stays on the web only. */
  .page :global(.batonly-mark) {
    display: none;
  }
  /* Give the friend page's grey panel room inside the app window. */
  .page :global(.card-list),
  .page :global(.hands) {
    padding: 1rem;
    box-sizing: border-box;
  }
  .field {
    max-width: 36rem;
    margin: 2rem auto;
  }
  .row {
    display: flex;
    gap: 0.5rem;
  }
  .row input {
    flex: 1;
  }
  .under {
    margin: 0.5rem 0 0;
  }
  .grey,
  .remove-link .link {
    color: var(--muted, #666);
  }
  .remove-link {
    text-align: center;
    font-size: 0.85em;
  }
  .link {
    background: none;
    border: none;
    padding: 0;
    text-decoration: underline;
    cursor: pointer;
  }
  .row-end {
    display: flex;
    justify-content: flex-end;
    gap: 0.5rem;
  }
  .ending {
    max-width: 36rem;
    margin: 2rem auto 0;
  }
</style>
