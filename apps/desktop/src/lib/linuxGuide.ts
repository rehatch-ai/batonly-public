// C58 (#1459): the owners' guide "Share from Linux in a terminal", and the own-device guide "Mark your own devices, in a
// terminal", both shipped with the app (no connection, always the installed version). DRAFT-FOR-DEE: every sentence here
// is a plain-words draft unless it says it is Dee's. Dee reads it as a first-time person, counts the steps and checks
// that each word is one the app also uses. Commands are fine here, in the terminal guides only: no other screen
// sentence names a command. A sentence nobody has decided is an empty `OPEN_` constant (none today).

export interface GuideStep {
  /** One plain sentence. Shown as text, never as markup. */
  text: string;
  /** A file's address, shown as an address and not as a line to type. */
  file?: string;
  /** Lines as they should look in a file, shown as an example and not as a line to type. */
  example?: string;
  /** One line under the example. */
  note?: string;
  /** The command to type, shown on its own line. */
  command?: string;
}

export interface GuideSection {
  id: string;
  heading: string;
  /** Paragraphs before the steps. */
  paragraphs?: readonly string[];
  steps: readonly GuideStep[];
  /** A closing line after the steps. */
  closing?: string;
}

export interface Guide {
  title: string;
  /** A notice above everything else. */
  notice?: string;
  intro: string;
  sections: readonly GuideSection[];
}

/** Dee's words, 15 Dec, final: near the top of the guide, where sharing starts. */
export const SUBSCRIPTION_PARAGRAPH =
  "A personal subscription is meant for your own use. Sharing on one is your choice. You can also give your agent an API key before you share.";

/** The app's own sentence (Dee), true for a terminal share too: the connector does the same (docs/dev/connector.md:101). */
export const OWN_AGENTS_PARAGRAPH =
  "While you share, your own OpenClaw agents lose dreaming, session memory and deep research and can ask less of each other; Batonly puts it all back when you stop.";

/** The page of the Beta Terms (the app's `BETA_TERMS_PAGE`, apps/desktop/src-tauri/src/site.rs). */
export const BETA_TERMS_ADDRESS = "https://batonly.ai/beta-terms";

/** The most a card may cost the owner (`ADMISSION_SPEND_USD`, crates/batonly-connector/src/daemon/invite_admit.rs; a test reads that file). */
export const CARD_LIMIT_USD = "0.50";

export const BETA_NOTICE = `Sharing from a terminal is under Batonly's Beta Terms, at ${BETA_TERMS_ADDRESS}. The first time you turn sharing on, the terminal asks you to agree to them.`;

// C102 (#1822): Dee's guide lines for the owner switches that were only in the app (17 Dec), word for word, each in
// the part its topic belongs to. Each names its own command inside the sentence, so it has no command line of its own.
export const SIX_WORDS_STEP =
  "Optional: check every new person with six words. Type: batonly invite six-words on. Invite links then stop working, and a new person can get in only with the Batonly app. To switch it off again, type off in place of on.";
export const SENTENCE_STEP =
  "Optional: change a card's sentence. Type: batonly connector skills sentence <agent> <card> 'your sentence'. Put a gap your friend fills in between square brackets, with a hint inside, for example [where]. Batonly saves it at once and shows the sentence as your friends will see it.";
export const AI_KEY_STEP =
  "To add an AI key for your friends' cards, put the key from OpenRouter in a file only you can read, then type: batonly connector key add <file>. To take it out again: batonly connector key remove.";
/** Not shown while web search is not released (Dee, F4: the command is left out of released builds until then). */
export const WEB_SEARCH_STEP =
  "Optional: let cards search the web. Put a key from Tavily in a file only you can read, then type: batonly connector web-search add <file>. To stop: batonly connector web-search remove.";
export const REMOVE_ALL_STEP =
  "To end everyone's access at once, including invite links not opened yet: batonly grant revoke --all.";
/** C102 item 4 (Dee, 17 Dec): under the step about who is let in. */
export const NAME_STEP =
  "Optional: give someone a name, so Batonly shows it in place of their device ID. Type: batonly pair name <device> 'Maya'. Find the device ID with batonly pair list. A name can't be changed once it's saved.";

export const LINUX_GUIDE: Guide = Object.freeze({
  title: "Share from Linux in a terminal",
  notice: BETA_NOTICE,
  intro: "Open a terminal. Each part below is for one job. Type only the lines for the job you want, and press Enter after each one.",
  sections: [
    {
      id: "install",
      heading: "Install the programs",
      steps: [
        { text: "Download the Linux programs for the terminal from Batonly's releases page, with the three files next to them: SHA256SUMS, SHA256SUMS.minisig and minisign.pub. The download's name has the version number in it." },
        { text: "Check the file SHA256SUMS first. The other two files have to be in the same folder.", command: "minisign -Vm SHA256SUMS -p minisign.pub" },
        { text: "Then check the download.", command: "sha256sum -c SHA256SUMS --ignore-missing" },
        { text: "Unpack it. Put the two programs, batonly and batonly-connector, in a folder on your path, such as ~/.local/bin.", command: "tar -xzf batonly-<version>-linux-x86_64.tar.gz" },
        { text: "Check that both run.", command: "batonly --version && batonly-connector --version" },
      ],
    },
    {
      id: "key",
      heading: "Save your AI key in a file",
      paragraphs: ["You need this for a Hermes agent, and for an OpenClaw agent that serves more than one friend."],
      steps: [
        { text: "Make an empty file that only you can read.", command: "mkdir -p ~/.config/batonly-provider && chmod 700 ~/.config/batonly-provider && (umask 077 && touch ~/.config/batonly-provider/model-key) && chmod 600 ~/.config/batonly-provider/model-key" },
        { text: "Open that file in a text editor, paste your key as its only line, and save." },
      ],
      closing: "The key is kept in that file only. Batonly reads it when sharing starts, and it goes to the company the key belongs to, never to Batonly.",
    },
    {
      id: "setup",
      heading: "Set it up the first time",
      paragraphs: [SUBSCRIPTION_PARAGRAPH, OWN_AGENTS_PARAGRAPH],
      steps: [
        { text: "Set sharing up. OpenClaw has to be installed and working first. If you set up OpenClaw or changed its AI account since it last started, start OpenClaw again first. OpenClaw keeps looking for its AI account where it was when it started, so until then your friends' cards can come back not done.", command: "batonly connector init --runtime openclaw --agent shared" },
        { text: "With Hermes, type hermes in place of openclaw. A Hermes agent can't take friends' cards without an AI key. Save the key in a file first, as the part above shows, and name that file in the settings, as the next step shows." },
        { text: "The program you set up here is the one Batonly shares. This version can't change it afterwards." },
        {
          text: "Open the settings file it made in a text editor. Set your agent's name and a short description. The lines to change look like this:",
          file: "~/.config/batonly-provider/connector/connector.toml",
          example:
            '[[agents]]\nid = "shared"\nname = "Sam\'s research agent"\ndescription = "Reads and summarises."\n\n# Hermes only: the file with your AI key, written out in full\n[runtime.model]\nprovider = "openrouter"\nmodel = "anthropic/claude-haiku-5.5"\napi_key_file = "/home/you/.config/batonly-provider/model-key"\nfriends = true',
          note: "Write the key file's address in full, with your own user name in place of you.",
        },
        { text: "See the cards your agent can offer.", command: "batonly connector skills list shared" },
        { text: "Switch one on. Type its name from that list in place of <card>. Do this for each card you want to lend.", command: "batonly connector skills on shared <card>" },
        { text: "Optional: let friends add a file to a card. Type the card's name in place of <card>. A friend can then add one text document of up to about 5 pages to a new card, used for that card only. It applies from each friend's next card. To switch it off again, type off in place of on.", command: "batonly connector skills files shared <card> on" },
        { text: SENTENCE_STEP },
      ],
    },
    {
      id: "check",
      heading: "Check it",
      steps: [
        { text: "Each line says what is fine, and how to fix what is not.", command: "batonly connector doctor" },
        { text: "If it names OpenClaw's setup settings, this removes them. It shows them first, asks once, and keeps a copy. Mostly nothing you use changes. If one of them is OpenClaw's tool profile, your own OpenClaw agents lose the optional tools that plugins add while you share, and Batonly puts them back when you stop; the question says so before you answer.", command: "batonly connector remove-openclaw-settings" },
      ],
    },
    {
      id: "signin",
      heading: "Turn sharing on",
      steps: [
        { text: "Turn sharing on. It then starts by itself every time you sign in.", command: "batonly connector service install" },
        { text: "If sharing has stopped, the Beta Terms may be waiting for your answer, for example after they changed. Type this line and answer the question:", command: "batonly connector service restart" },
        { text: "To keep sharing on after you sign out, and from the moment the computer starts, type this too.", command: "loginctl enable-linger" },
        { text: "See whether sharing is on.", command: "batonly connector service status" },
      ],
    },
    {
      id: "invite",
      heading: "Invite a friend",
      steps: [
        { text: "See the name your friends will see. They see it as \"Sam's agent\", with your name in it. If this computer has no name for you, they see \"your friend's agent\".", command: "batonly invite name" },
        { text: "To change it, type your first name in place of <name>. It is used on the links you make from then on.", command: "batonly invite name <name>" },
        { text: "Make a link. It lets one person in and works for 24 hours. Send it to your friend, who opens it in a browser and installs nothing. Sharing has to be on for this.", command: "batonly invite make" },
        { text: "To end a link before it is used, type this line. The terminal asks for the link. Paste it, then press Enter.", command: "batonly invite stop" },
        { text: SIX_WORDS_STEP },
      ],
    },
    {
      id: "second",
      heading: "A second friend",
      paragraphs: ["Without a key, your agent serves one friend at a time. A second friend who opens a link is not let in."],
      steps: [
        {
          text: "To let more friends in, change the settings file: add the isolation line under your agent, and the lines for the AI key below it. Then restart sharing.",
          file: "~/.config/batonly-provider/connector/connector.toml",
          example:
            '# under your agent\'s id line\nisolation = "per_requester"\n\n# at the end of the file (these lines are there already if your Hermes runs on an OpenRouter key)\n[runtime.model]\nprovider = "openrouter"\nmodel = "anthropic/claude-haiku-5.5"\napi_key_file = "/home/you/.config/batonly-provider/model-key"\nfriends = true',
          note: "If your Hermes already runs on an OpenRouter key, the lines for that key are there already; add only the isolation line. If it runs on another service or on a model on this computer, your friends' copies can't use it, because they need an OpenRouter key. Put an OpenRouter key in a file only you can read, and under [runtime.model] set provider = \"openrouter\" and api_key_file to that file's path. Then add the isolation line.",
          command: "batonly connector service restart",
        },
        { text: AI_KEY_STEP },
      ],
      closing: `You pay for what your friends' cards use, at most US$${CARD_LIMIT_USD} each time a friend passes one.`,
    },
    {
      id: "ask",
      heading: "Ask me before each task",
      steps: [
        { text: "Turn it on. Each card then waits until you answer.", command: "batonly connector skills ask shared on" },
        { text: "See the cards that are waiting for you.", command: "batonly connector pending" },
        { text: "Pass a card to your agent. Type its code from that list in place of <task>.", command: "batonly connector approve <task>" },
        { text: "Or decline it.", command: "batonly connector deny <task>" },
      ],
      closing: "A card you don't answer within a day goes back to your friend. If you open the Batonly app, the same cards are in your hand there.",
    },
    {
      id: "stop",
      heading: "Stop and start",
      steps: [
        { text: "Turn sharing off for now. It starts again by itself the next time you sign in, or when the computer starts if you typed the loginctl line above.", command: "batonly connector service stop" },
        { text: "Turn it on again.", command: "batonly connector service start" },
      ],
    },
    {
      id: "remove",
      heading: "Remove a person, or remove sharing",
      steps: [
        { text: "See who you let in.", command: "batonly pair list" },
        { text: NAME_STEP },
        { text: "Remove a person. Type their name or ID from the list in place of <name>. Sharing has to be on for this.", command: "batonly pair remove <name>" },
        { text: REMOVE_ALL_STEP },
        { text: "Take sharing off this computer. Batonly no longer starts when you sign in.", command: "batonly connector service uninstall" },
      ],
    },
  ],
});

/** The own-device guide: a screen of its own (the Mode 3 sentences show on every system), not a part of the Linux guide. */
export const OWN_DEVICE_GUIDE: Guide = Object.freeze({
  title: "Mark your own devices, in a terminal",
  intro: "Your own devices can run tools for each other once each is marked as yours on the other. Mark only a device that is really yours.",
  sections: [
    {
      id: "systems",
      heading: "Before you start",
      paragraphs: [
        "Running tools for each other works when the device that sends the task is a Mac with Apple silicon or a 64-bit Windows computer. A Linux computer can't send such tasks yet.",
        "On Windows, turn sharing on in the Batonly app. It then starts by itself each time you sign in. To confirm a mark on Windows, you type back a four-digit number.",
      ],
      steps: [
        { text: "On a Mac, the program called batonly is inside the Batonly app. Type this once in a terminal, then batonly works in that window.", command: "alias batonly=/Applications/Batonly.app/Contents/MacOS/batonly" },
        { text: "On Windows, the program is batonly.exe in the folder Batonly is installed in. This line, typed in PowerShell, shows the folder. Open PowerShell in that folder, and type .\\batonly in place of batonly.", command: "(Get-ItemProperty HKLM:\\Software\\Batonly\\Installer).Folder" },
      ],
    },
    {
      id: "list",
      heading: "See your devices",
      steps: [{ text: "See the devices this computer knows.", command: "batonly pair list" }],
    },
    {
      id: "check",
      heading: "Check the two devices with six words first",
      paragraphs: [
        "Two devices that were joined with an invite link have not been checked yet, and a device that hasn't been checked can't be marked. If you have already checked them, skip this part.",
        "Sharing has to be on where a device shares, and the Batonly app has to be closed on a device that doesn't.",
      ],
      steps: [
        { text: "On one device, start the check. Type the other device's ID from the list in place of <id>.", command: "batonly pair verify <id>" },
        { text: "On the other device, answer it. Type the first device's ID in place of <id>.", command: "batonly pair verify --respond <id>" },
        { text: "The first device waits. Don't type anything there yet." },
        { text: "The second device asks whether the other person is with you. Both devices are yours, so type y there." },
        { text: "Both devices now show six words, and each asks whether they are the same on both screens. Read them on both. If they are the same, type y on each device. If they differ, type n on each, and do not mark the device." },
      ],
    },
    {
      id: "mark",
      heading: "Mark a device",
      steps: [
        { text: "On this computer, mark the other device. Type its ID from that list in place of <id>. The first four characters are enough. Sharing has to be on for this.", command: "batonly connector own <id>" },
        { text: "On the other device, mark this computer. Close the Batonly app there first. Type this computer's ID from the list on that device in place of <id>. The first four characters are enough.", command: "batonly pair own <id>" },
        { text: "Each line asks you to confirm. To take a mark back, add --clear to the same line." },
      ],
    },
    {
      id: "approve",
      heading: "If a device changed how it runs tools",
      steps: [
        { text: "A task for that device isn't run until you approve its new settings. On the device that sends the task, close the Batonly app, then fetch the new settings.", command: "batonly task sync" },
        { text: "Approve them. Type that device's ID in place of <id>. Then send the task again.", note: "On Windows, a task that asks for internet access can't run yet. If the new settings ask for it, add --no-egress to this line to approve them without it.", command: "batonly agent mode3 approve <id>" },
      ],
    },
  ],
});
