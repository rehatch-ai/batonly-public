<script lang="ts">
  // "What can friends ask for?" (C44, #1445; Dee's picture 5; item 2456), in the `sharing` window only. The skills Batonly
  // found, each with a switch, all off until the owner switches on what they lend; "Something else" (on to start);
  // "Ask me before each task" (off to start); the name friends see; "Copy invite link" (C44 part 2, `OfferCopy`) and
  // the lines under it. The press may open the AI key box (C16, "copy" form) or the Windows "already lent" box (C17)
  // in place of the screen; both go back with "What can friends ask for?". Each switch is one press with no question: only this window may widen what friends
  // get (N10 § 2.3). Everything shown is the app's own words or the owner's own skill names and lines, as text only.
  // C45: the name of a skill switched on, with a chevron after it, opens its card (`OfferCard`) in place of the screen.
  // C85: Dee's grey line on the owner's own API key, under "Copy invite link" (`ownApiKeyLine`), from the same facts
  // the press reads (`offer_invite_facts`), read again with the screen.
  import { onMount, tick } from "svelte";
  import { api, type InviteFacts, type OfferName, type OfferSkill, type OfferSwitch, type OfferView, type SentencePart } from "../lib/api";
  import {
    ADD_NAME,
    ASK_EACH_TASK,
    CHANGED_LINE,
    NAME_CHANGE,
    NAME_LINE_BEFORE,
    NAME_TAKEN,
    NEEDS_TOOLS_LINE,
    NEEDS_TOOLS_MARK,
    NO_NAME,
    READ_FAILED,
    REFUSED_LINE,
    REFUSED_MARK,
    SECRETS_LINE,
    SOMETHING_ELSE,
    SWITCH_FAILED,
    TITLE,
    TRY_AGAIN,
    WAITING_OFF,
    WAITING_ON,
    CARD_BACK,
    lastLine,
    openCardLabel,
  } from "../lib/offer";
  import { ownApiKeyLine } from "../lib/ownApiKey";
  import { sharingChangesLine } from "../lib/sharingChanges";
  import { windowsLentBox } from "../lib/oneFriend";
  import type { AiKeyRuntime } from "../lib/aiKey";
  import AiKeyBox from "./AiKeyBox.svelte";
  import OfferCard from "./OfferCard.svelte";
  import OfferCopy from "./OfferCopy.svelte";
  import OfferNameBox from "./OfferNameBox.svelte";

  let {
    read = () => api.offerView(),
    change = (c: OfferSwitch) => api.offerSwitch(c),
    saveName = (n: string) => api.offerNameSet(n),
    saveSentence = (skill: string, sentence: SentencePart[]) => api.offerCardSentence(skill, sentence),
    cardLimitUsd = null,
    openPage = (page: "keys" | "terms") => api.sharingOpenPage(page),
    onNeedsTurnOn = () => {},
    inviteFacts = () => api.offerInviteFacts(),
    copyProps = {},
  }: {
    read?: () => Promise<OfferView>;
    change?: (c: OfferSwitch) => Promise<OfferView>;
    saveName?: (n: string) => Promise<OfferName>;
    saveSentence?: (skill: string, sentence: SentencePart[]) => Promise<OfferView>;
    /** For the AI key box's cost line (`sharing_view`); null leaves the line out. */
    cardLimitUsd?: string | null;
    openPage?: (page: "keys" | "terms") => Promise<void>;
    /** Sharing was off and turning it on needs the sharing window's "Turn sharing on" screen. */
    onNeedsTurnOn?: () => void;
    /** C85: the facts for the API key line (`offer_invite_facts`, reads only). */
    inviteFacts?: () => Promise<InviteFacts>;
    /** Tests only: what `OfferCopy` calls. */
    copyProps?: Record<string, unknown>;
  } = $props();

  let view = $state<OfferView | null>(null);
  let failed = $state<string | null>(null);
  // One press at a time: the switch pressed, until the connector answered.
  let busy = $state<string | null>(null);
  let naming = $state(false);
  // The skill whose card is open (C45).
  let opened = $state<string | null>(null);
  // The switch whose press didn't go through: its line is under that row (Dee), gone at the next press.
  let failedRow = $state<string | null>(null);
  // C44 part 2: a box the press of "Copy invite link" opened in place of the screen.
  let boxed = $state<null | { kind: "key"; runtime: AiKeyRuntime } | { kind: "lent"; holder: InviteFacts["holder"] }>(null);
  // The key was saved in that box: the link is copied at once when the screen is back (read once, at its mount).
  let copyAtOnce = $state(false);
  // C85: the facts the API key line needs; null until read, and when they can't be read (no line then).
  let facts = $state<InviteFacts | null>(null);
  let factsRead = 0;
  async function readFacts() {
    const n = ++factsRead;
    let f: InviteFacts | null;
    try {
      f = await inviteFacts();
    } catch {
      f = null;
    }
    // Only the latest read counts.
    if (n === factsRead) facts = f;
  }

  async function boxDone(saved: boolean) {
    boxed = null;
    copyAtOnce = saved;
    void readFacts();
    await tick();
    copyAtOnce = false;
    // The box closed: the focus goes back to the button that opened it.
    document.querySelector<HTMLElement>('[data-testid="offer-copy-invite"]')?.focus();
  }

  // A box opened in place of the screen: the focus goes into it (the pressed button is gone), to its OK in the
  // Windows box, else to its back link unless the key box took it already.
  $effect(() => {
    const kind = boxed?.kind;
    if (!kind) return;
    void tick().then(() => {
      if (boxed?.kind !== kind) return;
      const box = document.querySelector<HTMLElement>(kind === "lent" ? '[data-testid="offer-lent-box"]' : '[data-testid="offer-key-box"]');
      if (!box || box.contains(document.activeElement)) return;
      box.querySelector<HTMLElement>(kind === "lent" ? '[data-testid="offer-lent-ok"]' : '[data-testid="offer-box-back"]')?.focus();
    });
  });

  // The card closed: the focus goes back to the name that opened it.
  async function closeCard() {
    const skill = opened;
    opened = null;
    await tick();
    const opener = [...document.querySelectorAll<HTMLElement>('[data-testid="offer-open-card"]')].find(
      (b) => b.dataset.skill === skill,
    );
    // The skill went off meanwhile: the screen's title takes the focus.
    (opener ?? document.getElementById("offer-title"))?.focus();
  }

  async function load() {
    void readFacts();
    try {
      view = await read();
      failed = null;
    } catch {
      view = null;
      failed = READ_FAILED;
    }
  }

  onMount(() => void load());

  async function flip(box: HTMLInputElement, key: string, c: OfferSwitch) {
    if (busy !== null) {
      box.checked = !box.checked;
      return;
    }
    busy = key;
    failedRow = null;
    try {
      const v = await change(c);
      view = v;
      failed = null;
      // The box shows what the connector has now, also when that is not what was pressed.
      box.checked = isOn(v, c);
    } catch {
      // The switch shows what the connector has now (the switch may have gone through and only the read after it
      // failed): the box's own state is set, since an unchanged view does not redraw it. When the connector can't
      // be read either, no switch is shown at all rather than one that may be wrong.
      try {
        const v = await read();
        view = v;
        box.checked = isOn(v, c);
        failedRow = key;
      } catch {
        view = null;
        failed = READ_FAILED;
      }
    } finally {
      busy = null;
    }
  }

  // The box closed: the line shows the saved name at once, and the focus goes back to the link that opened it.
  async function closeName(saved: OfferName | null) {
    if (saved && view) view = { ...view, name: saved.name, nameFrom: saved.nameFrom };
    naming = false;
    await tick();
    (document.querySelector('[data-testid="offer-name-change"], [data-testid="offer-name-add"]') as HTMLElement | null)?.focus();
  }

  const skillKey = (s: OfferSkill) => `skill:${s.name}`;

  function isOn(v: OfferView, c: OfferSwitch): boolean {
    if (c.what === "something_else") return v.somethingElse;
    if (c.what === "ask_each_task") return v.askEachTask;
    return v.skills.find((s) => s.name === c.skill)?.on ?? false;
  }
  const changes = $derived(view ? sharingChangesLine(view.runtime) : null);
  const apiKeyLine = $derived(ownApiKeyLine(facts, view));
</script>

{#if boxed?.kind === "key"}
  <section class="offer" data-testid="offer-key-box">
    <button class="link" onclick={() => void boxDone(false)} data-testid="offer-box-back">{CARD_BACK}</button>
    <AiKeyBox form="copy" runtime={boxed.runtime} {cardLimitUsd} onDone={(saved) => void boxDone(saved)} {openPage} />
  </section>
{:else if boxed?.kind === "lent"}
  {@const box = windowsLentBox(boxed.holder)}
  <section class="offer" aria-labelledby="offer-lent-title" data-testid="offer-lent-box">
    <button class="link" onclick={() => void boxDone(false)} data-testid="offer-box-back">{CARD_BACK}</button>
    <h2 id="offer-lent-title">{box.title}</h2>
    {#each box.lines as l (l)}<p data-testid="offer-lent-line">{l}</p>{/each}
    <button class="primary" onclick={() => void boxDone(false)} data-testid="offer-lent-ok">{box.close}</button>
  </section>
{:else if opened !== null}
  <OfferCard
    skill={opened}
    {view}
    {read}
    {change}
    {saveSentence}
    onView={(v) => (view = v)}
    onBack={() => void closeCard()} />
{:else if naming && view}
  <OfferNameBox
    present={view.name}
    save={saveName}
    onSaved={(n) => void closeName(n)}
    onCancel={() => void closeName(null)} />
{:else}
  <section class="offer" aria-labelledby="offer-title" data-testid="offer-screen">
    <h2 id="offer-title" tabindex="-1">{TITLE}</h2>
    {#if view}
      <ul class="skills" data-testid="offer-skills">
        {#each view.skills as s (s.name)}
          <li class:grey={s.offer !== "offerable"} data-testid="offer-skill">
            <div class="row">
              {#if s.offer === "offerable" && s.on && s.card}
                <button
                  class="open"
                  aria-label={openCardLabel(s.title ?? s.name)}
                  data-skill={s.name}
                  onclick={() => (opened = s.name)}
                  data-testid="offer-open-card"
                  ><span class="name" id="offer-skill-{s.name}">{s.title ?? s.name}</span><span class="chevron" aria-hidden="true"
                    >›</span
                  ></button>
              {:else}
                <span class="name" id="offer-skill-{s.name}">{s.title ?? s.name}</span>
              {/if}
              {#if s.offer === "offerable"}
                <input
                  type="checkbox"
                  role="switch"
                  aria-labelledby="offer-skill-{s.name}"
                  checked={s.on}
                  disabled={busy !== null}
                  onchange={(e) => void flip(e.currentTarget, skillKey(s), { what: "skill", skill: s.name, on: e.currentTarget.checked })}
                  data-testid="offer-skill-switch" />
              {:else}
                <span class="mark" data-testid="offer-skill-mark">{s.offer === "needs_tools" ? NEEDS_TOOLS_MARK : REFUSED_MARK}</span>
              {/if}
            </div>
            {#if s.offer === "needs_tools"}
              <p class="line" data-testid="offer-skill-line">{NEEDS_TOOLS_LINE}</p>
            {:else if s.offer === "refused"}
              <p class="line" data-testid="offer-skill-line">{REFUSED_LINE}</p>
            {:else if s.changed}
              <p class="line" data-testid="offer-skill-line">{CHANGED_LINE}</p>
            {:else if s.line}
              <p class="line" data-testid="offer-skill-line">{s.line}</p>
            {/if}
            {#if s.waiting}<p class="line muted" data-testid="offer-skill-waiting">{s.on ? WAITING_ON : WAITING_OFF}</p>{/if}
            {#if failedRow === skillKey(s)}<p class="attention" role="alert" data-testid="offer-switch-failed">{SWITCH_FAILED}</p>{/if}
          </li>
        {/each}
      </ul>
      <p class="muted" data-testid="offer-secrets">{SECRETS_LINE}</p>
      <div class="row">
        <span id="offer-something-else">{SOMETHING_ELSE}</span>
        <input
          type="checkbox"
          role="switch"
          aria-labelledby="offer-something-else"
          checked={view.somethingElse}
          disabled={busy !== null}
          onchange={(e) => void flip(e.currentTarget, "something_else", { what: "something_else", on: e.currentTarget.checked })}
          data-testid="offer-something-else" />
      </div>
      {#if failedRow === "something_else"}<p class="attention" role="alert" data-testid="offer-switch-failed">{SWITCH_FAILED}</p>{/if}
      <div class="row">
        <span id="offer-ask">{ASK_EACH_TASK}</span>
        <input
          type="checkbox"
          role="switch"
          aria-labelledby="offer-ask"
          checked={view.askEachTask}
          disabled={busy !== null}
          onchange={(e) => void flip(e.currentTarget, "ask_each_task", { what: "ask_each_task", on: e.currentTarget.checked })}
          data-testid="offer-ask" />
      </div>
      {#if failedRow === "ask_each_task"}<p class="attention" role="alert" data-testid="offer-switch-failed">{SWITCH_FAILED}</p>{/if}
      <p data-testid="offer-name">
        {#if view.name !== null}
          {NAME_LINE_BEFORE} <bdi>{view.name}</bdi>{#if view.nameFrom === "computer"}<span class="muted">{" · "}{NAME_TAKEN}</span>{/if}
          <button class="link" onclick={() => (naming = true)} data-testid="offer-name-change">{NAME_CHANGE}</button>
        {:else}
          {NAME_LINE_BEFORE} "{NO_NAME}"
          <button class="link" onclick={() => (naming = true)} data-testid="offer-name-add">{ADD_NAME}</button>
        {/if}
      </p>
    {:else if failed}
      <p class="attention" role="alert" data-testid="offer-failed">{failed}</p>
      <button onclick={() => void load()} data-testid="offer-try-again">{TRY_AGAIN}</button>
    {/if}
    <OfferCopy
      disabled={view === null}
      {copyAtOnce}
      onKeyBox={(runtime) => (boxed = { kind: "key", runtime })}
      onLent={(holder) => (boxed = { kind: "lent", holder })}
      {onNeedsTurnOn}
      {...copyProps} />
    {#if apiKeyLine}<p class="muted own-key" data-testid="offer-own-api-key">{apiKeyLine}</p>{/if}
    {#if view}
      <p data-testid="offer-last-line">{lastLine(view, changes)}</p>
    {/if}
  </section>
{/if}

<style>
  /* C85: one small grey line (Dee). */
  .own-key {
    color: var(--muted, #6b7280);
    font-size: 0.875em;
  }
  .skills {
    list-style: none;
    padding: 0;
  }
  .row {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 8px;
  }
  .grey {
    opacity: 0.6;
  }
  .line {
    margin: 2px 0 8px;
  }
  .open {
    background: none;
    border: none;
    padding: 0;
    font: inherit;
    cursor: pointer;
    text-align: left;
  }
  .chevron {
    margin-left: 6px;
  }
  .link {
    background: none;
    border: none;
    padding: 0;
    text-decoration: underline;
    cursor: pointer;
  }
</style>
