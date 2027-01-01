<script lang="ts" module>
  /** What the main window shows (C46): one view per entry of the list at the side. */
  export type MainView = "my-agent" | "friends-agent" | "box-setup" | `person:${string}`;
  export const MY_AGENT = "My agent";
  export const USE_A_FRIENDS_AGENT = "Use a friend's agent";
  export const SET_UP_SHARING = "Set up sharing";
  export const SETTINGS = "Settings";
</script>

<script lang="ts">
  // The list at the side (C46, #1447): "My agent" (first, chosen when the app opens), the people (the name the owner
  // typed, or the kind of device, through `personName`; never a device code), "Use a friend's agent", "Settings".
  import type { PersonName } from "../lib/personName";

  let {
    view,
    people,
    onView,
    onSettings,
  }: {
    view: MainView;
    people: { device: string; name: PersonName }[];
    onView: (v: MainView) => void;
    onSettings: () => void;
  } = $props();
</script>

<nav class="side" aria-label="Batonly">
  <ul>
    <li>
      <button class:on={view === "my-agent"} aria-current={view === "my-agent" ? "page" : undefined} onclick={() => onView("my-agent")}>
        {MY_AGENT}
      </button>
    </li>
    {#each people as p (p.device)}
      {@const v = `person:${p.device}` as MainView}
      <li>
        <button class="person" class:on={view === v} aria-current={view === v ? "page" : undefined} onclick={() => onView(v)}>
          <bdi>{p.name.start}</bdi>
        </button>
      </li>
    {/each}
    <li>
      <button
        class:on={view === "friends-agent"}
        aria-current={view === "friends-agent" ? "page" : undefined}
        onclick={() => onView("friends-agent")}>
        {USE_A_FRIENDS_AGENT}
      </button>
    </li>
    <li>
      <button
        class:on={view === "box-setup"}
        aria-current={view === "box-setup" ? "page" : undefined}
        onclick={() => onView("box-setup")}>
        {SET_UP_SHARING}
      </button>
    </li>
    <li><button onclick={onSettings}>{SETTINGS}</button></li>
  </ul>
</nav>

<style>
  .side {
    border-right: 1px solid var(--line);
    background: var(--panel);
    overflow-y: auto;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 8px;
    display: grid;
    gap: 2px;
  }
  button {
    width: 100%;
    text-align: left;
    border: 0;
    border-radius: 8px;
    background: transparent;
    padding: 8px 10px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  button:hover {
    background: var(--hover);
  }
  button.on {
    background: var(--selected);
  }
  .person {
    padding-left: 20px;
  }
</style>
