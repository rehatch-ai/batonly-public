<script lang="ts">
  // The owner's setup-once screen (Phase 3, slice X10): the installed agent,
  // the approved sharing-step words and tick, the skills (all off until
  // switched on; only the switched-on ones are copied), the one-time sign-in
  // and "Continue", which is enabled only when every step is ready. After it
  // finishes the screen shows the completed setup and nothing is asked per
  // task.
  import { onMount } from "svelte";
  import { api } from "../lib/api";
  import {
    AGENT_TITLE,
    CHECK_AGAIN,
    COMPLETE_LINE,
    COMPLETE_TITLE,
    CONTINUE,
    NO_AGENT,
    READ_FAILED,
    RECHECK_LINE,
    SHARING_STEP_TICK,
    SHARING_STEP_WORDS,
    SHARING_TITLE,
    SIGN_IN_BUTTON,
    SIGN_IN_LINE,
    SIGN_IN_NEEDS_ATTENTION,
    SIGN_IN_TITLE,
    SIGN_IN_READY,
    SIGN_IN_STARTING,
    SIGN_IN_TRY_AGAIN,
    SKILLS_FAILED,
    SKILLS_LINE,
    SKILLS_NONE,
    SKILLS_TITLE,
    SKILL_UNAVAILABLE,
    SWITCH_FAILED,
    TICK_FAILED,
    TITLE,
    agentFoundLine,
    agentNotSupportedLine,
    agentTitle,
    errorLine,
    type BoxSetupSkill,
    type BoxSetupView,
  } from "../lib/boxSetup";

  let {
    read = () => api.boxSetupState(),
    accept = (accepted: boolean, wordsVersion: number) => api.boxSetupAccept(accepted, wordsVersion),
    setSkill = (name: string, on: boolean) => api.boxSetupSkill(name, on),
    signIn = () => api.boxSetupSignIn(),
    finish = () => api.boxSetupContinue(),
  }: {
    read?: () => Promise<BoxSetupView>;
    accept?: (accepted: boolean, wordsVersion: number) => Promise<BoxSetupView>;
    setSkill?: (name: string, on: boolean) => Promise<BoxSetupView>;
    signIn?: () => Promise<BoxSetupView>;
    finish?: () => Promise<BoxSetupView>;
  } = $props();

  let view = $state<BoxSetupView | null>(null);
  let readFailed = $state(false);
  let busy = $state<string | null>(null);
  let tickFailed = $state(false);
  let skillFailed = $state<string | null>(null);
  let signInError = $state<string | null>(null);
  let continueError = $state<string | null>(null);

  async function load() {
    if (busy !== null) return;
    busy = "load";
    tickFailed = false;
    skillFailed = null;
    signInError = null;
    continueError = null;
    try {
      const next = await read();
      if (!next || typeof next !== "object") throw new Error("invalid setup view");
      view = next;
      readFailed = false;
    } catch {
      view = null;
      readFailed = true;
    } finally {
      busy = null;
    }
  }

  onMount(() => void load());

  async function tick(box: HTMLInputElement, checked: boolean) {
    if (busy !== null || !view) {
      box.checked = !checked;
      return;
    }
    busy = "tick";
    tickFailed = false;
    try {
      view = await accept(checked, view.words_version);
    } catch {
      box.checked = !checked;
      tickFailed = true;
    } finally {
      busy = null;
    }
  }

  async function toggleSkill(box: HTMLInputElement, skill: BoxSetupSkill, checked: boolean) {
    if (busy !== null) {
      box.checked = !checked;
      return;
    }
    busy = `skill:${skill.name}`;
    skillFailed = null;
    try {
      view = await setSkill(skill.name, checked);
    } catch {
      box.checked = !checked;
      skillFailed = skill.name;
    } finally {
      busy = null;
    }
  }

  async function startSignIn() {
    if (busy !== null) return;
    busy = "sign-in";
    signInError = null;
    try {
      view = await signIn();
    } catch (error) {
      const code = (error as { code?: unknown } | null)?.code;
      signInError = errorLine(typeof code === "string" ? code : "sign_in_failed");
    } finally {
      busy = null;
    }
  }

  async function proceed() {
    if (!view?.can_continue || busy !== null) return;
    busy = "continue";
    continueError = null;
    try {
      view = await finish();
    } catch (error) {
      const code = (error as { code?: unknown } | null)?.code;
      continueError = errorLine(typeof code === "string" ? code : "save_failed");
    } finally {
      busy = null;
    }
  }
</script>

{#if readFailed || view?.record_error}
  <section class="setup" aria-labelledby="box-setup-title" data-testid="box-setup-read-failed">
    <h2 id="box-setup-title">{TITLE}</h2>
    <p class="attention" role="alert" data-testid="box-setup-read-error">
      {readFailed ? READ_FAILED : errorLine(view?.record_error?.code)}
    </p>
    <button onclick={() => void load()} disabled={busy !== null} data-testid="box-setup-retry">{CHECK_AGAIN}</button>
  </section>
{:else if view === null}
  <section class="setup" aria-labelledby="box-setup-title" data-testid="box-setup-loading">
    <h2 id="box-setup-title">{TITLE}</h2>
  </section>
{:else if view.complete}
  <section class="setup" aria-labelledby="box-setup-title" data-testid="box-setup-complete">
    <h2 id="box-setup-title">{COMPLETE_TITLE}</h2>
    {#if view.completed}
      <p data-testid="box-setup-complete-agent">
        {agentTitle(view.completed.agent)}{view.completed.version ? ` ${view.completed.version}` : ""}
      </p>
    {/if}
    <p data-testid="box-setup-complete-line">{COMPLETE_LINE}</p>
  </section>
{:else}
  <section
    class="setup"
    aria-labelledby="box-setup-title"
    data-testid="box-setup-screen"
    data-can-continue={view.can_continue ? "true" : "false"}
    data-blockers={view.blockers.join(" ")}>
    <h2 id="box-setup-title">{TITLE}</h2>

    <section class="part" aria-labelledby="box-setup-agent-title" data-testid="box-setup-agent">
      <h3 id="box-setup-agent-title">{AGENT_TITLE}</h3>
      {#if view.agent}
        {#if view.agent.supported}
          <p data-testid="box-setup-agent-found">{agentFoundLine(view.agent)}</p>
          {#if view.recovery_agent}
            <p data-testid="box-setup-recheck">{RECHECK_LINE}</p>
          {/if}
        {:else}
          <p class="attention" role="alert" data-testid="box-setup-agent-unsupported">{agentNotSupportedLine(view.agent)}</p>
        {/if}
      {:else}
        <p class="attention" role="alert" data-testid="box-setup-agent-error">
          {view.find_error ? errorLine(view.find_error.code) : NO_AGENT}
        </p>
      {/if}
      {#if !view.agent?.supported || view.recovery_agent || continueError}
        <button onclick={() => void load()} disabled={busy !== null} data-testid="box-setup-agent-retry">{CHECK_AGAIN}</button>
      {/if}
    </section>

    <section class="part" aria-labelledby="box-setup-sharing-title" data-testid="box-setup-sharing">
      <h3 id="box-setup-sharing-title">{SHARING_TITLE}</h3>
      <p data-testid="box-setup-words">{SHARING_STEP_WORDS}</p>
      <label class="tick">
        <input
          type="checkbox"
          checked={view.accepted}
          disabled={busy !== null}
          onchange={(e) => void tick(e.currentTarget, e.currentTarget.checked)}
          data-testid="box-setup-tick" />
        <span data-testid="box-setup-tick-text">{SHARING_STEP_TICK}</span>
      </label>
      {#if tickFailed}
        <p class="attention" role="alert" data-testid="box-setup-tick-failed">{TICK_FAILED}</p>
      {/if}
    </section>

    {#if view.agent?.supported}
      <section class="part" aria-labelledby="box-setup-skills-title" data-testid="box-setup-skills">
        <h3 id="box-setup-skills-title">{SKILLS_TITLE}</h3>
        <p class="muted" data-testid="box-setup-skills-line">{SKILLS_LINE}</p>
        {#if view.skills_error}
          <p class="attention" role="alert" data-testid="box-setup-skills-error">
            {errorLine(view.skills_error.code) || SKILLS_FAILED}
          </p>
          <button onclick={() => void load()} disabled={busy !== null} data-testid="box-setup-skills-retry">{CHECK_AGAIN}</button>
        {:else if view.skills.length === 0}
          <p data-testid="box-setup-skills-none">{SKILLS_NONE}</p>
        {:else}
          <ul class="skills" data-testid="box-setup-skill-list">
            {#each view.skills as skill (skill.name)}
              <li data-testid="box-setup-skill-row" data-skill={skill.name}>
                <label class="skill">
                  <input
                    type="checkbox"
                    role="switch"
                    checked={skill.enabled}
                    disabled={busy !== null || !skill.available}
                    onchange={(e) => void toggleSkill(e.currentTarget, skill, e.currentTarget.checked)}
                    data-testid="box-setup-skill"
                    data-skill={skill.name} />
                  <span data-testid="box-setup-skill-name">{skill.label || skill.name}</span>
                </label>
                {#if !skill.available}
                  <p class="muted" data-testid="box-setup-skill-unavailable">{SKILL_UNAVAILABLE}</p>
                {/if}
                {#if skillFailed === skill.name}
                  <p class="attention" role="alert" data-testid="box-setup-skill-failed">{SWITCH_FAILED}</p>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </section>

      <section class="part" aria-labelledby="box-setup-sign-in-title" data-testid="box-setup-sign-in">
        <h3 id="box-setup-sign-in-title">{SIGN_IN_TITLE}</h3>
        {#if view.sign_in.error}
          <p class="attention" role="alert" data-testid="box-setup-sign-in-error">{errorLine(view.sign_in.error.code)}</p>
          <button onclick={() => void startSignIn()} disabled={busy !== null} data-testid="box-setup-sign-in-button">{SIGN_IN_TRY_AGAIN}</button>
        {:else if view.sign_in.state === "signed_in"}
          <p data-testid="box-setup-sign-in-ready">{SIGN_IN_READY}</p>
        {:else if view.sign_in.state === "signing_in"}
          <p data-testid="box-setup-sign-in-starting">{SIGN_IN_STARTING}</p>
        {:else}
          <p data-testid="box-setup-sign-in-line">{SIGN_IN_LINE}</p>
          {#if view.sign_in.state === "needs_attention"}
            <p class="muted" data-testid="box-setup-sign-in-attention">{SIGN_IN_NEEDS_ATTENTION}</p>
          {/if}
          <button class="primary" onclick={() => void startSignIn()} disabled={busy !== null} data-testid="box-setup-sign-in-button">{SIGN_IN_BUTTON}</button>
        {/if}
        {#if signInError}
          <p class="attention" role="alert" data-testid="box-setup-sign-in-failed">{signInError}</p>
        {/if}
      </section>
    {/if}

    {#if continueError}
      <p class="attention" role="alert" data-testid="box-setup-continue-failed">{continueError}</p>
    {/if}
    <button class="primary continue" disabled={!view.can_continue || busy !== null} onclick={() => void proceed()} data-testid="box-setup-continue">
      {CONTINUE}
    </button>
  </section>
{/if}

<style>
  .setup {
    display: grid;
    gap: 14px;
    max-width: 560px;
  }
  h2,
  h3,
  p {
    margin: 0;
  }
  .part {
    display: grid;
    gap: 8px;
  }
  .tick,
  .skill {
    display: flex;
    gap: 8px;
    align-items: flex-start;
  }
  .skills {
    margin: 0;
    padding: 0;
    list-style: none;
    display: grid;
    gap: 8px;
  }
  .muted {
    color: var(--muted, #555);
  }
  .attention {
    color: var(--attention, #b42318);
  }
  .continue {
    justify-self: start;
  }
</style>
