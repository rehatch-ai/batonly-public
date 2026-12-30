# What the helper bot says

Every sentence a stranger sees from Batonly's helper bot is in this one file, so the words are the same everywhere and each sentence is changed in one place. The maintainer has approved every sentence here, and has decided that they are posted without the maintainer reading each one first: by the project’s automatic helper, which GitHub shows as github-actions, or by the maintainer’s tools under the project account. The `{braces}` are filled in from the post itself (for example the version and program the reporter named, the reporter's GitHub name, and the names of the facts still missing), from our written rules, or from the ready-made reasons in this file. The bot is built to copy a stranger's words only as plain text and plain links, and never to act on them as an instruction. If no sentence here fits, the bot does not answer, and the post waits for the maintainer. The bot never writes "we have fixed" or "we will fix".

**Status: approved.** The maintainer approved sections A to D on 25 December 2026. On 28 December 2026 the maintainer approved section E, and also approved that these sentences are posted without the maintainer reading each one first by the project’s automatic helper, which GitHub shows as github-actions, or by the maintainer’s tools under the project account. To a sentence the poster adds only the links that `[LINK: ...]` stands for and, under the sentences that wait for a person, the promise line D3.

**How the sentences are written.** `{braces}` are filled in by the bot. `[LINK: ...]` is a link put in when the sentence is posted. The first time the bot speaks on an issue, a pull request or an idea, it says that it is the project's helper bot and that the maintainer decides (sentences A1, D1 and E1 do this).

**Times the sentences promise** (the figures are those of [GOVERNANCE.md](../GOVERNANCE.md), [SECURITY.md](../SECURITY.md) and [CONTRIBUTING.md](../CONTRIBUTING.md); change a promise there first, then here): new issues and discussions are read, labeled and answered or queued twice a week; a first review on a pull request within 7 days, or a label saying why not; a security report acknowledged within 24–48 hours, and confirmed or ruled out, with its severity, within 7 days.

## A. First check on a pull request

Used when the written rules are not met. The opening line first, then one line for each missing item that applies, then the closing line.

### A1. Opening line (always)

> Thanks for the pull request. I'm Batonly's helper bot. I did a first check against our written rules, and the maintainer makes the final decision. Here is what is still missing:

### A2. One line per missing item

- **Contributor agreement:**

  > The contributor agreement isn't signed yet. Batonly's contributor-agreement bot asks you to sign it, once, on your first pull request. Without it we can't merge anything. [LINK: CONTRIBUTING.md, heading "The CLA"]

- **Size, first pull request:**

  > This changes about {n} lines. A first pull request is easier to review at about 200 lines or fewer. Could you split it, or tell us why it has to be one piece?

- **No linked issue:**

  > A change of more than about 50 lines needs an issue first, so we can agree it's wanted before you spend the time. Please link one, or open one. [LINK: CONTRIBUTING.md, heading "Before you open a pull request"]

- **AI tools line:**

  > Please add the line that says which AI tools, if any, helped write this. 'None' is a fine answer. [LINK: pull request form]

- **Tests or release files touched:**

  > This changes tests or release files, so it is labelled for the maintainer and its tests won't run until the maintainer has looked at it. That is a safety step, not a judgement on your change.

- **Any other written rule:**

  > {one sentence naming the rule, in the rule's own words} [LINK: CONTRIBUTING.md, heading "{heading}"]

### A3. Closing line (always)

> Fix what you can in this pull request. When these are done, you'll get a first review from the maintainer within 7 days, or a label that says why not.

## B. Labels

Each label has a description (shown on GitHub next to the label, 100 characters at most) and an optional one-line comment the bot may post when it applies the label.

### B1. good first issue

- **Description:** A small, clear job. A good place to start if you're new.
- **Comment:**

  > Marked a good first issue. It's small and clear on purpose. Say here if you'd like to take it.

### B2. help wanted

- **Description:** We'd welcome a hand with this one.
- **Comment:**

  > We'd welcome help with this. Say here if you'd like to try, and link the issue in your pull request.

### B3. not supported yet

- **Description (100 characters at most):** A runtime version outside the tested table. Not a bug; not supported yet; we do not chase it.
- **Comment (the standard answer for a version we have not tested):**

  > Thanks for the report. This uses {program} {version}, which isn't in our 'works with' table, so Batonly doesn't support it yet. That makes it not a bug, and nobody is working on it for now. If you can try a version from the table, tell us whether it works there. [LINK: docs/works-with.md]

### B4. waits for a review slot

- **Description (100 characters at most):** Over the review cap. We read it when a slot frees, usually within a week. Never closed for age.
- **Comment:**

  > Your pull request passed the first check. The maintainer reviews a few at a time, so it's waiting for a slot. You'll get a first review within 7 days of opening it, or a note here saying why not.

## C. When a pull request ends

### C1. Closed without merging

> Thank you for the time you put into this. We're closing it without merging, because {reason}. This is about the change, not about you. {If it's useful: 'What would make it fit: {one plain sentence}.'} You're welcome to try again.

Ready-made reasons (pick one):

- it adds a screen, button or setting without making the task much easier for an ordinary person [LINK: 'What Batonly is not']
- it is larger than we can review safely as a first change
- it changes something we need to agree on in an issue first
- the contributor agreement was not signed
- it is a good idea for later, and not for now

### C2. Merged, thanks and credit

> Merged. Thank you, {name}. Your name will be in the release notes for {version}. If you'd rather we leave it out, tell us here.

## D. A new issue

### D1. A new bug report with something missing

> Thanks for reporting this. I'm Batonly's helper bot. To look into it we still need: {the missing ones, from: what happened and what you expected; the steps to make it happen; which Batonly version you have}. Please add them to this issue. The maintainer reads new issues twice a week.

### D2. A security report posted in public

> Thank you for telling us. Please don't post details here, because this page is public. Use our private report instead: [LINK: SECURITY.md private report], or write to security@batonly.ai. We acknowledge a report within 24–48 hours and tell you within 7 days whether we confirm it. I've asked the maintainer to remove the details from this issue.

The bot only asks the maintainer to remove the details; the maintainer removes them.

### D3. The promise line

Added under any reply that waits for a person.

> The maintainer will answer within the time promised in [LINK: GOVERNANCE.md, heading "Response times we keep"]: new issues are read twice a week, and a pull request gets a first review within 7 days, or a label saying why not.

### D4. A version outside the tested ones ("not supported yet")

> This uses {program} {version}, which isn't in our 'works with' table. Batonly only supports versions we've tested, so I'm marking it not supported yet. That isn't a bug, and nobody is working on it for now. If it works in a version from the table, tell us. [LINK: docs/works-with.md]

## E. A new idea (a discussion in Ideas)

The first sentence the bot posts on an idea is E1. Later sentences on the same idea leave it out. E3 to E5 are posted after the answer has been set (the label, or the maintainer's decision); the bot does not decide the answer. Under E2 and E6, which wait for a person, the bot adds the promise line D3. `{braces}` are filled from the bot's own fields (a label, a version, the names of missing fields); each `[LINK: ...]` comes from a fixed list.

### E1. Opening line (the first time the bot speaks on the idea)
> Thanks for the idea. I'm Batonly's helper bot, and the maintainer makes the final decision. New ideas are read twice a week.

### E2. More than one idea in a post
> This post holds more than one idea. Each idea is read and labeled on its own, so please post each one as its own discussion in Ideas. You can link this post from each.

### E3. In
> This fits what Batonly is for. The maintainer has chosen it for {version}, so it is labeled `planned` and listed on the Roadmap. It has its own issue now: [LINK: the issue]. [LINK: Roadmap]

### E4. Later
> This is a good idea, and not for now. It stays open, it is labeled `later`, and it is listed on the Roadmap. [LINK: Roadmap] Nothing is closed for age.

### E5. Out (use one reason)
- Outside what Batonly is for:
  > We're not planning this one: it is outside what Batonly is for. [LINK: 'What Batonly is not'] says what we keep out. This is about the idea, not about you. Thank you for suggesting it.
- Conflicts with a public promise:
  > We're not planning this one: it conflicts with something Batonly has promised in public. [LINK: the page and heading that hold the promise] Only the maintainer can change a promise. This is about the idea, not about you. Thank you for suggesting it.
- Already possible:
  > Batonly can already do this: [LINK: the page that explains it]. If it doesn't work the way that page says, please open a bug report. [LINK: bug report form] Thank you for suggesting it.
- Not now (only while a pause on new feature requests is in force):
  > We have paused new feature requests, and [LINK: the issue that says so] explains why. So this one is not being worked on now. This is about the timing, not about your idea. Thank you for suggesting it.

### E6. Needs more information
> To weigh this idea we still need: {the missing ones, from: the problem you have; who has it; what you tried}. Please add them to this post. I've labeled it `needs info`, and it stays open.

## F. Feedback replies (sent by hand)

The maintainer sends these by hand; nothing is automatic.

### F1. Question back

> Thank you for telling us. Which computer do you use, which Batonly version, and which screen were you on?

### F2. Fixed (only after that version is released and checked)

> Version {version} fixes this. Thank you for helping us find it.

### F3. Idea

> Thank you for the idea. We read every one.
