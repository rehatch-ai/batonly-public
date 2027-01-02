<script lang="ts">
  // "My agent" (C46, #1447): the cards friends passed to the owner's agent, sorted by whose hand each is in. A group
  // with nothing in it is not shown, heading included; with all three empty one line stands in their place.
  //
  // Before anyone has access and before any card came in, the page is C44's (`emptyAgent`: the find-and-check and
  // the offer screen); C44 renders the `noCards` snippet it is given once its check passed. Without C44's part, the
  // page shows `noCards` itself.
  //
  // "Pass to my agent" and "Decline" are never here: "Open" brings up the card's own box, the one place they are
  // (C47, N10). "Stop" only ends work and is one press, with no question after it.
  //
  // While the approvals list cannot be read, one line stands at the top of "In your hand" with "Check again" beside
  // it (`handUnreadable`); the group then shows even if it is otherwise empty, the one exception to the rule above.
  //
  // Everything a friend wrote is text only: Svelte's text interpolation, never {@html}, never a link.
  import type { Snippet } from "svelte";
  import { CANT_SHOW_WAITING, CHECK_AGAIN } from "../lib/handUnreadable";
  import {
    FINISHED_TODAY,
    IN_YOUR_HAND,
    NO_CARDS,
    OPEN,
    STOP,
    WAITING_FOR_YOU,
    WHAT_YOUR_AGENT_OFFERS,
    WITH_YOUR_AGENT,
    allEmpty,
    type OwnerGroups,
  } from "../lib/ownerCards";
  import type { PersonName } from "../lib/personName";
  import { SIGN_IN_BUTTON, errorLine } from "../lib/boxSetup";
  import OwnerGloves from "./OwnerGloves.svelte";

  let {
    groups,
    hasPeople,
    onOpenCard,
    onStop,
    onOffers,
    emptyAgent,
    handUnreadable = false,
    onCheckAgain,
    openLines = {},
    onSignIn,
  }: {
    groups: OwnerGroups;
    /** Someone has access (a paired friend). */
    hasPeople: boolean;
    onOpenCard: (taskId: string) => void;
    /** Resolves when the connector took the stop (or failed: the row then stays). */
    onStop: (taskId: string) => Promise<void>;
    onOffers: () => void;
    emptyAgent?: Snippet<[Snippet]>;
    /** The approvals list cannot be read and a card may be waiting: the line shows. */
    handUnreadable?: boolean;
    /** "Check again": read the list again. Resolves when the read ended, read or not. */
    onCheckAgain?: () => Promise<void>;
    /** Per card: why its last Open could not open the box (`lib/openCardLine.ts`); gone at the next press. */
    openLines?: Record<string, string>;
    /** Re-run the one-time sign-in for a card stopped by an unusable sign-in. Resolves when it started. */
    onSignIn?: (taskId: string) => Promise<void>;
  } = $props();

  let checking = $state(false);
  async function checkAgain() {
    if (checking || !onCheckAgain) return;
    checking = true;
    try {
      await onCheckAgain();
    } finally {
      checking = false;
    }
  }

  let stopping = $state<Set<string>>(new Set());
  async function stop(taskId: string) {
    if (stopping.has(taskId)) return;
    stopping = new Set([...stopping, taskId]);
    try {
      await onStop(taskId);
    } finally {
      const next = new Set(stopping);
      next.delete(taskId);
      stopping = next;
    }
  }

  // All stopped cards share one sign-in and one Terminal session.
  let signingIn = $state(false);
  let signInFailed = $state<{ taskId: string; line: string } | null>(null);
  async function signIn(taskId: string) {
    if (signingIn || !onSignIn) return;
    signingIn = true;
    signInFailed = null;
    try {
      await onSignIn(taskId);
    } catch (error) {
      const code = (error as { code?: unknown } | null)?.code;
      signInFailed = { taskId, line: errorLine(typeof code === "string" ? code : "sign_in_failed") };
    } finally {
      signingIn = false;
    }
  }

  const empty = $derived(allEmpty(groups));
  const started = $derived(hasPeople || !empty || handUnreadable);
</script>

{#snippet noCards()}
  <div class="no-cards" data-testid="no-cards">
    <p>{NO_CARDS}</p>
    <button onclick={onOffers}>{WHAT_YOUR_AGENT_OFFERS}</button>
  </div>
{/snippet}

{#snippet title(person: PersonName, cardName: string | null)}
  <span class="title"><bdi>{person.start}</bdi>{#if cardName}{" · "}<bdi>{cardName}</bdi>{/if}</span>
{/snippet}

<section class="my-agent" aria-label="My agent">
  {#if !started}
    {#if emptyAgent}{@render emptyAgent(noCards)}{:else}{@render noCards()}{/if}
  {:else}
    <div class="top">
      <button class="link" onclick={onOffers} data-testid="offers-link">{WHAT_YOUR_AGENT_OFFERS}</button>
    </div>
    {#if empty && !handUnreadable}
      <p class="none" data-testid="no-cards">{NO_CARDS}</p>
    {/if}
    {#if groups.hand.length > 0 || handUnreadable}
      <h2>{IN_YOUR_HAND}</h2>
    {/if}
    {#if handUnreadable}
      <div class="unreadable" data-testid="hand-unreadable">
        <p role="status">{CANT_SHOW_WAITING}</p>
        <button class="quiet" disabled={checking} onclick={() => void checkAgain()}>{CHECK_AGAIN}</button>
      </div>
    {/if}
    {#if groups.hand.length > 0}
      <ul data-testid="in-your-hand">
        {#each groups.hand as r (r.taskId)}
          <li class="row hand">
            <OwnerGloves friend={r.person.start} />
            <div class="main">
              {@render title(r.person, r.cardName)}
              <p class="wrote">{r.text}</p>
              {#each r.files as f, i (i)}<p class="file"><bdi>{f}</bdi></p>{/each}
              <p class="state">{WAITING_FOR_YOU}</p>
              {#if openLines[r.taskId]}<p class="state" role="status" data-testid="open-failed">{openLines[r.taskId]}</p>{/if}
            </div>
            <button class="quiet" onclick={() => onOpenCard(r.taskId)}>{OPEN}</button>
          </li>
        {/each}
      </ul>
    {/if}
    {#if groups.agent.length > 0}
      <h2>{WITH_YOUR_AGENT}</h2>
      <ul data-testid="with-your-agent">
        {#each groups.agent as r (r.taskId)}
          <li class="row">
            <div class="main">{@render title(r.person, r.cardName)}</div>
            {#if r.since}<span class="when">{r.since}</span>{/if}
            <button class="quiet" disabled={stopping.has(r.taskId)} onclick={() => void stop(r.taskId)}>{STOP}</button>
          </li>
        {/each}
      </ul>
    {/if}
    {#if groups.finished.length > 0}
      <h2>{FINISHED_TODAY}</h2>
      <ul data-testid="finished-today">
        {#each groups.finished as r (r.taskId)}
          <li class="row">
            <div class="main">
              {@render title(r.person, r.cardName)}
              {#if r.cause}<p class="cause">{r.cause}</p>{/if}
              {#if r.signInRequired}
                {#if signInFailed?.taskId === r.taskId}
                  <p class="cause" role="status" data-testid="finished-sign-in-failed">{signInFailed.line}</p>
                {/if}
                <button
                  class="quiet sign-in"
                  disabled={signingIn || !onSignIn}
                  onclick={() => void signIn(r.taskId)}
                  data-testid="finished-sign-in">{SIGN_IN_BUTTON}</button>
              {/if}
            </div>
            <span class="when"><span class="mark">{r.mark}</span>{#if r.took}{" "}{r.took}{/if}</span>
          </li>
        {/each}
      </ul>
    {/if}
  {/if}
</section>

<style>
  .my-agent {
    padding: 16px 20px;
    overflow-y: auto;
  }
  .unreadable {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 6px 0 10px;
  }
  .unreadable p {
    margin: 0;
  }
  .top {
    display: flex;
    justify-content: flex-end;
  }
  .link {
    border: 0;
    background: transparent;
    color: var(--muted);
    text-decoration: underline;
    padding: 2px 0;
  }
  h2 {
    font-size: 13px;
    font-weight: 600;
    color: var(--muted);
    margin: 18px 0 6px;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 6px;
  }
  .row {
    display: flex;
    align-items: flex-start;
    gap: 12px;
    padding: 10px 12px;
    border: 1px solid var(--line);
    border-radius: 8px;
  }
  .main {
    flex: 1;
    min-width: 0;
  }
  .title {
    font-weight: 560;
  }
  .wrote {
    margin: 4px 0 0;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .file,
  .state,
  .cause {
    margin: 4px 0 0;
    font-size: 12px;
    color: var(--muted);
  }
  .when {
    font-size: 12px;
    color: var(--muted);
    white-space: nowrap;
  }
  .mark {
    font-weight: 560;
  }
  .quiet {
    border: 1px solid var(--line);
    background: transparent;
  }
  .sign-in {
    margin-top: 8px;
  }
  .none,
  .no-cards p {
    color: var(--muted);
  }
</style>
