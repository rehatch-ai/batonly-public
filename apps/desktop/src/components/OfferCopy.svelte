<script lang="ts">
  // "Copy invite link" on "What should your agent offer?" (C44 part 2, #1445), with Dee's lines of 16 Dec. A press
  // reads what it needs first (`offer_invite_facts`): C17's `atCopyInvite` decides between the AI key box (C16), the
  // Windows "already lent" box and a copy; sharing that is off is turned on first (Rust's own question), sharing that
  // is starting is waited for, and sharing that isn't working says so with "See why". The link is made and taken once
  // (`offer_invite_copy`) and goes straight to the clipboard through the one helper (`lib/clipboard.ts`); it is never
  // shown, kept or logged here. A failed copy ends that link again (`offer_invite_stop`); if stopping fails too, the
  // existing still-open line and "End that link" button show (never the link). If the window closes during the wait,
  // nothing is copied. Only our words; the holder is named by `personName` (typed name or kind).
  import { onDestroy, onMount } from "svelte";
  import { api, type InviteFacts } from "../lib/api";
  import { copyText } from "../lib/clipboard";
  import { failureFor, type Failure } from "../lib/failure";
  import { atCopyInvite } from "../lib/oneFriend";
  import {
    COPIED,
    COPY_FAILED,
    COPY_INVITE,
    LINK_COPIED,
    MAKING,
    NOT_WORKING,
    ON_AND_COPIED,
    PAUSED_NO_LINK,
    ONE_PERSON,
    SEE_WHY,
    STILL_STARTING,
    TOOK_TOO_LONG,
    TURNING_ON_FIRST,
  } from "../lib/offer";
  import { LEFT_OVER_LINE, SHARING_WATCH, watchUntil, type WatchTimes } from "../lib/shareFlow";
  import { LEFT_AS_IT_WAS, type TurnedOn } from "../lib/shareStart";
  import { NO_LINK_COPIED_SIX_WORDS_ON } from "../lib/sixWords";
  import FailureBox from "./FailureBox.svelte";

  let {
    disabled = false,
    copyAtOnce = false,
    onKeyBox,
    onLent,
    onNeedsTurnOn,
    facts = () => api.offerInviteFacts(),
    make = () => api.offerInviteCopy(),
    write = copyText,
    stop = (link: string) => api.offerInviteStop(link),
    turnOn = () => api.sharingTurnOn(false),
    seeWhy = () => api.sharingSeeWhy(),
    times = SHARING_WATCH,
    slowMs = 2_000,
    copiedMs = 2_000,
  }: {
    /** The screen couldn't be read: the owner should not hand out a link without seeing what it gives (Dee). */
    disabled?: boolean;
    /** The AI key was just saved in the box this press opened: copy at once, with no new decision. */
    copyAtOnce?: boolean;
    /** The AI key box (C16) in its "copy" form, for this program. */
    onKeyBox: (runtime: "openclaw" | "hermes") => void;
    /** Windows, while a person has access: the "already lent" box (C17). */
    onLent: (holder: InviteFacts["holder"]) => void;
    /** Sharing was off and turning it on needs more than the question (a check to fix, the subscription warning):
     * the sharing window's "Turn sharing on" screen takes over. */
    onNeedsTurnOn: () => void;
    facts?: () => Promise<InviteFacts>;
    make?: () => Promise<{ link: string }>;
    write?: (text: string) => Promise<void>;
    /** Ends the just-made link again when the copy fails; rejects if stopping failed too. */
    stop?: (link: string) => Promise<void>;
    turnOn?: () => Promise<TurnedOn>;
    seeWhy?: () => Promise<void>;
    times?: WatchTimes;
    slowMs?: number;
    copiedMs?: number;
  } = $props();

  // A code as Rust sends it: the owner's invite codes carry a dot (`invite.not_connected`), which `failureCode` drops.
  function failureCode(e: unknown): string {
    const c = typeof e === "object" && e !== null && "code" in e ? (e as { code: unknown }).code : null;
    return typeof c === "string" && /^[a-z0-9_]{1,40}(\.[a-z0-9_]{1,40})?$/.test(c) ? c : "other";
  }

  let busy = $state(false);
  // The button reads "Copied" for two seconds after a copy.
  let copied = $state(false);
  // From the first copy until the owner leaves the screen.
  let onePerson = $state(false);
  // The grey line under the button: making, the wait for sharing, or how it ended.
  let line = $state<string | null>(null);
  let notWorking = $state(false);
  let paused = $state(false);
  let failure = $state<Failure | null>(null);
  // A link whose copy failed and whose stop failed too: kept only so "End that link" can retry it, never shown.
  let openLink = $state<string | null>(null);
  let ending = $state(false);
  let gone = false;
  let stopWatch: (() => void) | null = null;
  const timers = new Set<ReturnType<typeof setTimeout>>();
  const later = (ms: number, f: () => void) => {
    const t = setTimeout(() => {
      timers.delete(t);
      f();
    }, ms);
    timers.add(t);
    return t;
  };
  onDestroy(() => {
    gone = true;
    stopWatch?.();
    for (const t of timers) clearTimeout(t);
  });

  onMount(() => {
    if (copyAtOnce) void press(true);
  });

  /** Sharing answers: true once `offer_invite_facts` says it is on, false when the wait ran out (or the screen left). */
  function waitForSharing(): Promise<boolean> {
    return new Promise((done) => {
      stopWatch = watchUntil(
        async () => (await facts()).sharing === "on",
        (why) => {
          stopWatch = null;
          done(why === "settled" && !gone);
        },
        times,
      );
    });
  }

  // Makes the link and copies it. For its first two seconds nothing else shows; after that "Making your link…", and a
  // copy after such a wait leaves "Your link is copied." (Dee: the two-second "Copied" is too easy to miss then).
  let copiedTimer: ReturnType<typeof setTimeout> | null = null;
  async function copy(waited: boolean) {
    let slow = false;
    const making = later(slowMs, () => {
      slow = true;
      if (!waited) line = MAKING;
    });
    let link: string;
    try {
      link = (await make()).link;
    } catch (e) {
      if (gone) return;
      // Dee (15 Dec): six words came on while the link was being made; her own line, not the general box.
      if (failureCode(e) === "invite.six_words_on") {
        line = NO_LINK_COPIED_SIX_WORDS_ON;
        return;
      }
      line = null;
      failure = failureFor(failureCode(e), { fix: "try_again" });
      return;
    } finally {
      clearTimeout(making);
      timers.delete(making);
    }
    if (gone) return;
    try {
      await write(link);
    } catch {
      // The link was already made: end it again right away so no unknown live link stays.
      try {
        await stop(link);
        if (!gone) {
          line = COPY_FAILED;
          openLink = null;
        }
      } catch {
        if (!gone) {
          line = COPY_FAILED;
          openLink = link;
        }
      }
      return;
    }
    if (gone) return;
    copied = true;
    onePerson = true;
    // A second copy inside the two seconds shows its own two seconds.
    if (copiedTimer !== null) {
      clearTimeout(copiedTimer);
      timers.delete(copiedTimer);
    }
    copiedTimer = later(copiedMs, () => {
      copied = false;
      copiedTimer = null;
    });
    line = waited ? ON_AND_COPIED : slow ? LINK_COPIED : null;
  }

  async function endOpenLink() {
    if (openLink === null || ending || gone) return;
    ending = true;
    try {
      await stop(openLink);
      if (!gone) openLink = null;
    } catch {
      // Still open: keep the existing line and button so the owner can try again.
    } finally {
      ending = false;
    }
  }

  async function press(keySaved = false) {
    if (busy || disabled) return;
    busy = true;
    failure = null;
    notWorking = false;
    paused = false;
    line = null;
    try {
      if (keySaved) {
        await copy(false);
        return;
      }
      let f: InviteFacts;
      try {
        f = await facts();
      } catch (e) {
        if (!gone) failure = failureFor(failureCode(e), { fix: "try_again" });
        return;
      }
      if (gone) return;
      let waited = false;
      if (f.sharing === "not_working") {
        line = null;
        notWorking = true;
        return;
      }
      // C61: paused (running, the lockdown refusing): nothing is copied, as for not working, with its own line.
      if (f.sharing === "paused") {
        line = null;
        paused = true;
        return;
      }
      if (f.sharing === "off") {
        let r: TurnedOn;
        try {
          r = await turnOn();
        } catch (e) {
          if (gone) return;
          const code = failureCode(e);
          // Cancel on the question changes nothing on the screen.
          line = null;
          if (!LEFT_AS_IT_WAS.includes(code)) failure = failureFor(code, { fix: "try_again" });
          return;
        }
        if (gone) return;
        if (!r.on) {
          line = null;
          onNeedsTurnOn();
          return;
        }
        line = TURNING_ON_FIRST;
        waited = true;
      } else if (f.sharing === "starting") {
        line = STILL_STARTING;
        waited = true;
      }
      if (waited) {
        if (!(await waitForSharing())) {
          if (!gone) line = TOOK_TOO_LONG;
          return;
        }
        try {
          f = await facts();
        } catch (e) {
          if (!gone) failure = failureFor(failureCode(e), { fix: "try_again" });
          return;
        }
        if (gone) return;
      }
      // A program that can't be read can't be checked for the key box or the Windows box: nothing is copied then.
      if (f.runtime === null) {
        line = null;
        failure = failureFor(null, { fix: "try_again" });
        return;
      }
      const at = atCopyInvite({ runtime: f.runtime, windows: f.windows, keySaved: f.keySaved, someoneHasAccess: f.someoneHasAccess });
      if (at.show === "key_box") {
        line = null;
        onKeyBox(at.runtime);
        return;
      }
      if (at.show === "windows_lent") {
        line = null;
        onLent(f.holder);
        return;
      }
      await copy(waited);
    } finally {
      if (!gone) busy = false;
    }
  }
</script>

<div class="copy" data-testid="offer-copy">
  <button class="primary" disabled={busy || disabled} onclick={() => void press()} data-testid="offer-copy-invite">{copied ? COPIED : COPY_INVITE}</button>
  {#if line}<p class="muted" role="status" data-testid="offer-copy-line">{line}</p>{/if}
  {#if openLink !== null}
    <p role="alert" data-testid="offer-copy-link-open">{LEFT_OVER_LINE}</p>
    <button class="link" disabled={ending} onclick={() => void endOpenLink()} data-testid="offer-copy-end-link">End that link</button>
  {/if}
  {#if notWorking}
    <p role="alert" data-testid="offer-copy-not-working">
      {NOT_WORKING}
      <button class="link" onclick={() => void seeWhy().catch(() => {})} data-testid="offer-copy-see-why">{SEE_WHY}</button>
    </p>
  {/if}
  {#if paused}
    <p role="alert" data-testid="offer-copy-paused">
      {PAUSED_NO_LINK}
      <button class="link" onclick={() => void seeWhy().catch(() => {})} data-testid="offer-copy-see-why">{SEE_WHY}</button>
    </p>
  {/if}
  {#if failure}<FailureBox {failure} {busy} onFix={() => void press()} testid="offer-copy-failed" />{/if}
  {#if onePerson}<p data-testid="offer-one-person">{ONE_PERSON}</p>{/if}
</div>

<style>
  .copy {
    display: grid;
    gap: 6px;
    justify-items: start;
  }
  .muted {
    color: var(--muted, #6b7280);
  }
  .link {
    background: none;
    border: none;
    padding: 0;
    text-decoration: underline;
    cursor: pointer;
  }
</style>
