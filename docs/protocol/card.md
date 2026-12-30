# Cards: what a friend passes (Phase 2D)

For Phase 2D "Pass a card" (#1466, C65), from the design note part two ([phase2d-note-part2.md](../dev/phase2d-note-part2.md): N18, N20, N22, N23 and N24, reviewed, including a security review, and merged on 14 Dec 2026; decision rows in [mvp-decisions.md § Phase 2D](../mvp-decisions.md#phase-2d-pass-a-card-drafts-from-the-note-c0-and-c64)). **Built in the engine (C18, #1419):** the cards on the Agent Card, passing a card (its shapes, the built words, rules 1 to 8 at admission, the sentence record, the answer's limit) and the file switch at the start; the owner's settings are kept as the Cards entry of [connector.md](../dev/connector.md) says. **Built for versions (C21, #1422):** `card_id` and `version` in the metadata, the count, a change's conversation checked at its start ([Versions of a piece](#versions-of-a-piece)). **Built in the engine (C20, #1421):** the drafted sentence and the owner's own sentence (`card.sentence_set`), as `skills.<id>.card.sentence` below says. **Built in the engine (C22, #1423):** a question from the agent, on both agent programs ([below](#a-question-from-the-agent)); the friend's page is to show it as one of C36's moments (not built yet). **Specified, not built yet:** C25 (the file at rest); C23 built "Ask me before each task" ([below](#ask-me-before-each-task)); the friend's page is C34 onward. Threat model rows `PD-1` (a card is a label) and `PD-6` (a friend's file) ([threat-model.md § Phase 2D](../security/threat-model.md#phase-2d-pass-a-card-draft-rows-c0-and-c64)). It builds on [invite.md](invite.md): a friend is a device admitted there, holding [the grant at admission](grant.md#the-grant-at-admission-phase-2d).

In this document the **owner** is B and the **friend** is A: the friend's page in a browser, or a Batonly app. A **card** is one skill the owner switched on, as a friend sees it. "Card" here never means the A2A Agent Card; that one is called the **Agent Card**, and it is how cards travel. Schemas: [schemas/agent-card-extension.schema.json](schemas/agent-card-extension.schema.json) (`cards`, `card`), [schemas/payload.schema.json](schemas/payload.schema.json) (`task_sidecar.card`). Test vector: [examples/card.vector.json](examples/card.vector.json). Examples: `agent-card-extension.cards*.json`, `payload-card*.json`.

**The accepted risk (PD-1).** A card is a label, not a wall. A friend can write anything in a gap, and a friend who changes the page can send anything under a card's name, or use "Something else" if it is on. Every skill switched on is in front of the agent for every card. What bounds a friend is not the card: the agent has no tools (no files, no memory, no commands), only the lookup tool when lookups are on; the time limit; the cost limit where the gate is used; and each friend's own copy. No screen says a friend can ask only for what the cards offer. What the rules below do buy: the fixed words of the sentence come from the owner's computer, never from the page.

## Values

The one place for the numbers of this document. "Characters" are Unicode scalar values (code points), as JSON Schema's `maxLength` counts them.

| Name | Value | Where it is used | Status |
| --- | --- | --- | --- |
| `card_gap_chars` | 500 characters | Each gap's words, as sent | Decided (N18) |
| `card_chars` | 4,000 characters | The built words of a first pass: the sentence's fixed words, every gap's words and the note, with the two line breaks before the note ([Building the words](#building-the-words)) | Decided (N18) |
| `card_change_note_chars` | 2,000 characters | The note of "Ask for a change" | Decided (N18) |
| `something_else_chars` | 4,000 characters | The friend's words on "Something else" | Decided (N18) |
| `card_answer_chars` | 2,000 characters | An answer to the agent's question. The page labels it "Your note" (C22), so it has the note's limit | Proposed (C65; N18 names no limit for an answer) |
| `card_gaps_max` | 4 | Gaps in one sentence. Batonly drafts one or two (N20); the owner may change the sentence | Proposed (C65) |
| `card_fixed_chars` | 500 characters | The sentence's fixed words, all text parts together | Proposed (C65) |
| `card_hint_chars` | 60 characters | A gap's hint, such as "what you need" | Proposed (C65) |
| `card_draft_line_chars` | not used | Dropped: every card uses one form, "<Name>: [what you need]", whatever the length of the skill's one line, so no length rule is needed; the default 200 goes unused | Reversed (Dee's rule, approved by Steerer, 16 Dec 2026; was a default Batonly picked, Petra, 15 Dec 2026, C20) |
| `card_file_bytes` | 16,384 bytes, said as "about 5 pages" | The one file a first pass may carry: the Agent Card's `limits.max_file_bytes` and `max_total_file_bytes` on an agent offered as cards | Decided (N22) |
| `card_files_per_pass` | 1 | File parts on a first pass with the card's file switch on; none on a change, an answer or "Something else" | Decided (N22: "a file") |
| `card_approval_wait` | 24 hours | How long a card waits in the owner's hand: the grant's `timeouts.approval_s`, today's default (O11) | Decided (N24) |

The file kinds are the engine's text types, the same list it puts in `limits.file_media_types` today (`text/*`, JSON, XML, YAML, TOML; `runtime::files::media_types`). No other kind is accepted in this phase (N22, Sam's decision of 12 Dec).

## The characters a friend may send

Every gap, note, answer and "Something else" is plain text: no character a person cannot see or that moves text around. The base is the rule the owner's decline note has today ([task-lifecycle.md § Auth-required](task-lifecycle.md#auth-required-b-approves), `DeclineNote`): a tab is refused, and so is every character `batonly_core::text::is_hidden` covers (control characters, bidirectional controls, zero-width characters, variation selectors and the other default-ignorable code points, U+2028 and U+2029). Two changes from that rule:

- **No line break in a gap.** A line feed is allowed in a note, a change note, an answer and "Something else", never in a gap: a gap is a phrase inside the owner's sentence, so a friend cannot fake the two line feeds before the note or start a new line that reads as the owner's fixed words. Every other line break (CR, U+0085, U+2028, U+2029) is refused everywhere already.
- **Ordinary emoji are allowed** (decided 14 Dec 2026), so a friend whose phone keyboard types ☀️ or a family emoji is not refused. An **emoji code point** is one with the Unicode property `Extended_Pictographic`, as `batonly_core::text` reads it for the approval view (the `regex` crate's tables, Unicode 16.0 today). Three characters depend on their neighbours; where they are allowed, this rule treats them as visible, not hidden:
  - U+FE0F (emoji presentation) only directly after an emoji code point: never at the start, never doubled, never after a letter or digit (so a keycap such as 1️⃣, digit + U+FE0F + U+20E3, is refused for now).
  - A skin-tone modifier (U+1F3FB–U+1F3FF) only directly after an emoji code point.
  - U+200D (zero-width joiner) only between two emoji: the character after it is an emoji code point, and the one before it is an emoji code point, or a U+FE0F or skin-tone modifier allowed above (so ❤️‍🔥 and 👩🏽‍💻 pass). Never at either end, never doubled, never next to a letter.

  Regional-indicator flag pairs (🇵🇹) are visible characters and were never refused. Everything else stays refused, never stripped: U+FE0E (text presentation) and every other variation selector, tag characters (U+E0000–U+E007F, so the tag-sequence flags such as England's too), bidirectional controls, the other zero-width characters, U+2028, U+2029 and control characters. The allowance is this card rule's only: `batonly_core::text::is_hidden` does not change, and the decline note and every other caller of it keep refusing or escaping these characters as today.

The rule refuses text; it never removes characters, so the agent gets every character the owner approved, a ZWJ sequence included. The card approval view is the one of [task-lifecycle.md § Auth-required](task-lifecycle.md#auth-required-b-approves), and characters that draw can still move text out of sight there (many blank lines in a note, a long run of wide spaces in a gap): that view shows each such run as one marker, never dropped ([ui-contract.md § Hidden-text markers](../dev/ui-contract.md#hidden-text-markers)). It shows the allowed emoji as they are, as the ordinary uses task-lifecycle.md § Auth-required names (one joiner between shown characters, one presentation selector), but still counts the joiners, so text with many joined emoji can bring the notice that they can carry hidden text. [examples/card.vector.json](examples/card.vector.json) has a case for each of these; the runs are accepted there, since the view, not the rule, deals with them.

The friend's side removes white space at both ends before it sends. The connector counts and checks what it receives, as received, and does not trim.

The rule for a gap holds for what the owner writes into a sentence too (C20): the connector refuses to keep a sentence whose fixed words or hints break it, so the only line breaks in the built words are the two before the note and those in the note.

## How cards travel to the friend

Cards travel in the Agent Card, in `card.update` ([envelope.md § Inner payload](envelope.md#inner-payload)), signed by the owner's device ([agent-card.md § Signing](agent-card.md#signing)). No new payload type is needed. After admission the owner's computer sends `invite.accept`, `grant.issue` and then `card.update` ([invite.md § Steps](invite.md#steps), step 4). Any change the owner makes to a card (a switch, the sentence, a skill on or off, lookups) re-issues the Agent Card with `card_revision` + 1 and sends `card.update` to every friend, so an open page changes without the friend doing anything (C18): a sentence or a file switch at the skills watch's next look (every 30 seconds), a skill switched on or off, and lookups switched on or off (C27), at the connector's next start, which comes at a quiet moment (C19).

An agent is **offered as cards** when its compute extension `params` carries `cards`. Every rule below applies to every task to such an agent; an agent without `cards` keeps today's rules, with one addition: it takes a change (`{"change_of": <task ID>}`, one `text` note, `referenceTaskIds` equal to `change_of`, no file, the skill of the task it names) of an earlier task of the same conversation, which is Version 1 of its piece, and runs it as a task of that card with the next version (2, 3, …); every other `card` sent to such an agent is still invalid params (`-32602`). The connector writes `cards` only while the owner's record of what the agent offers exists, which the owner's first switch makes (a connector set up with `batonly connector init` alone has none). The friend's page reads an Agent Card without `cards` as an agent with no skill cards, and "Something else" exactly as the grant says, never as one it cannot read (Tess's Hermes finding; `wire.mjs` `cardsRefusal`, `cardsMessage`).

```json
"cards": {"lookups": false},
"skills": {
  "trip-planner": {
    "runs_in": ["chat"],
    "card": {
      "sentence": [{"text": "Use Trip planner for "}, {"gap": "what you need", "word": "a weekend by the sea"}, {"text": "."}],
      "files": false
    }
  }
}
```

| Field | Meaning |
| --- | --- |
| `cards.lookups` | "Can look things up online", the one switch for the whole agent (N18, N21). Each card shows it as a line, not as a switch of its own. `true` once the owner's connector has started with the agent's lookups on (C27), not when they were only asked for (a Hermes without its `mcp` package is the exception: it has no tool). Required, so `false` is written although it is a default value ([agent-card.md § Signing](agent-card.md#signing), step 2) |
| `skills.<id>` | The card's skill. Its name and one line are the A2A `AgentSkill`'s `name` and `description` in the Agent Card's `skills[]`, which the engine already has. On an agent offered as cards, every listed skill has a `card`, and the friend's side offers no skill without one |
| `skills.<id>.card.sentence` | The sentence with gaps: a list of parts, each exactly one of `{"text": "<fixed words>"}` or `{"gap": "<hint>", "word": "<the owner's word>"}`. At least one gap and at most `card_gaps_max`. `hint` is what an empty gap shows; `word`, when present, is the word the gap starts with, at most `card_gap_chars`. Drafted by rule from the skill's name only, never by a model (N20, C20): "<Name>: [what you need]", with the readable name (the skill ID in place of a name that breaks the rule for fixed words). The readable name of a skill whose only name is its ID (Dee, 16 Dec 2026): hyphens and underscores become spaces, and so does a dot except one between two digits; runs of spaces become one and the ends are trimmed; a lower-case first letter becomes a capital and nothing else changes case ("loan-calculator" reads "Loan calculator", "GitHub-helper" "GitHub helper"); a name of only marks stays as it is. The card, the owner's row and the friend's list title show the same name; a terminal keeps the ID. The draft is not stored; the connector makes it again from the same name wherever the card is needed, so the Agent Card, admission and the owner's screen agree. The owner can change any word and any gap (`card.sentence_set`, [connector.md](../dev/connector.md), Cards); the owner's sentence is kept and replaces the draft until the owner goes back to it |
| `skills.<id>.card.files` | "Friends can add a file", the card's own switch (N18, N22). Required, so `false` is written |

"Something else" is on when the grant's `plain_chat` for the agent is not `never` ([grant.md § The grant at admission](grant.md#the-grant-at-admission-phase-2d)); the Agent Card does not repeat it. When the Agent Card and the grant disagree, the grant wins, as always ([agent-card.md § Signing](agent-card.md#signing), Verify, step 6): a card whose skill the grant does not list is not offered.

## Passing a card

A pass is an ordinary `SendMessage` ([task-lifecycle.md § Submitting a task](task-lifecycle.md#submitting-a-task)) with the sidecar naming the card's skill and carrying `card`. **The friend's side sends the card and the words for each gap, never finished text** (N18). There is no member for finished text: `card` is closed, so a sidecar `card` with any other member is malformed (`-32602`). The note says the connector ignores such a field; refusing it is stricter and leaves no doubt about what the agent got.

```json
"message": {"messageId": "…", "contextId": "<new>", "role": "ROLE_USER",
            "parts": [{"text": "Two of us, and we like walking."}]},
"task": {"grant_id": "…", "grant_revision": 1, "agent_id": "shared", "skill_id": "trip-planner", "mode": 1,
         "card": {"gaps": ["a weekend by the sea"], "card_revision": 2}}
```

| What the friend does | `skill_id` | `card` | Message parts | `referenceTaskIds` |
| --- | --- | --- | --- | --- |
| Passes a card (Version 1) | the card's | `{"gaps": [<words>, …], "card_revision": <n>}`: one string per gap, in the sentence's order, and the `card_revision` of the Agent Card the friend typed against | At most one `text` part, the note ("+ Add a note"); at most `card_files_per_pass` file part, only when the card's `files` is on | absent; a new `contextId` |
| "Something else" (Version 1) | absent | absent | Exactly one `text` part, the friend's words, at most `something_else_chars` | absent; a new `contextId` |
| "Ask for a change" (Version n + 1) | as on Version 1 (otherwise `-32602`) | `{"change_of": "<card ID>"}` | Exactly one `text` part, the note, at most `card_change_note_chars`. No file | `["<card ID>"]`, equal to `change_of` (otherwise `-32602`) |
| Answers the agent's question | (sidecar may be omitted, as today) | absent | Exactly one `text` part, at most `card_answer_chars` | absent; `message.taskId` is the task, as today |

A message to an agent offered as cards holds no `data` part, and no part beyond those in its row; a `card` with no `skill_id` other than a change of a "Something else" card, and a first pass or "Something else" in a `contextId` that already has a card, are malformed too. Each is invalid params (`-32602`), not a rejected task: an honest page never sends it. A `raw` part stays `input_too_large`, as today.

**A resubmission** (`resubmit_of`, the friend's own or the connector's, [task-lifecycle.md § Resubmission](task-lifecycle.md#resubmission)) carries no `card`: it takes the skill, the card and the built words from the task it resubmits, and keeps that task's `card_id` and `version`. Rule 2 below does not apply to it, and its `referenceTaskIds` names the task it resubmits, as today. One version at a time holds for it too (C21): a version is not resubmitted, by the friend or by the connector, while another version of its card is open or after a later version was admitted; the friend's resubmission is then `REJECTED`, `not_resubmittable`, and the friend asks for a change instead.

### Building the words

The connector builds what the agent gets from the sentence it holds, never from the page:

1. The sentence's parts in order: each `text` part as it is, each gap replaced by the friend's words for it.
2. If the message has a note: two line feeds, then the note.

Nothing is added around a gap or the note, so the built words are exactly what the friend's page shows on the card's back. The runtime gets them after the connector's line naming the skill, as today ([agent-card.md § Skills](agent-card.md#skills)). The owner's approval view, when "Ask me before each task" is on, shows the built words ([task-lifecycle.md § Auth-required](task-lifecycle.md#auth-required-b-approves)). [examples/card.vector.json](examples/card.vector.json) lists sentences, gaps and notes with the built words or the refusal each gives; C18's tests and [validate.py](validate.py) check the same file.

### What the connector refuses

At admission, after the skill rule ([task-lifecycle.md § Admission](task-lifecycle.md#admission), rule 3) and before the mode, for every task to an agent offered as cards. The first failure ends the task `REJECTED` with that reason ([errors.md § Task reasons](errors.md#task-reasons)):

1. **A card switched off or unknown** is the grant's: a skill the grant does not list is `skill_denied` (`default_skill_policy` is `never`), and with "Something else" off a task with no skill is `plain_chat_denied`.
2. **A first pass without `card`**, under a skill whose Agent Card entry has one: `card_needed`. An app that predates cards sends a skill with free text and is refused with a plain reason, never half accepted.
3. **A change whose card is gone**: `change_of` names no card of this friend in this `contextId`, or one whose conversation is no longer kept (after 30 days, at removal, or when the friend's copy was reset): `card_gone`. The page then offers to pass the card again (C21). A card is kept while the task store keeps any of its versions: each version goes 30 days after it ended, Version 1 first, and the conversation goes with the context's last task. A conversation that is gone in the agent program while the store still keeps the card is found when the change starts ([Versions of a piece](#versions-of-a-piece)). A change while a version of the card is still open (not ended) is invalid params (`-32602`): one version at a time (Proposed, C65; N23 does not say). A change after a version that ended `FAILED` or `CANCELED` is allowed.
4. **The sentence the friend typed against is not the one the connector holds now**: the card's sentence changed after the pass's `card_revision`, or the number of gaps does not match: `card_gaps`. `card_revision` is counted per agent and grant ([agent-card.md § The Batonly compute extension](agent-card.md#the-batonly-compute-extension)), and every friend has a grant of their own, so the connector keeps the record **per grant and card**: the `card_revision` of the last `card.update` it sent that grant whose sentence differs from the one it sent that grant before (or of the first it sent that grant). A pass whose `card_revision` is lower than that is refused, and so is every pass of the card while that grant has not yet been sent the card's current sentence (its `card.update` still on the way). A sentence changed and then changed back counts as two changes. A friend admitted after the owner changed the sentence has, as the record, the `card_revision` of their own first `card.update`, so they can pass the card; another friend's numbers never enter. (One counter per agent across all grants would also work, but it would change what agent-card.md says `card_revision` counts, and it would tell a friend how many re-issues other friends got.) For this refusal the connector sends that friend's current Agent Card (`card.update`) before the `REJECTED` response, so the page shows the sentence as it is now. This is what happens to an honest friend whose owner changed the sentence while they typed, and it means the friend's words never land in another gap or another sentence. A change of only a switch, or of another card, does not refuse the pass.
5. **A character the rule above refuses**, in a gap (a line feed included), the note, a change note or "Something else": `input_hidden_text`.
6. **A gap that is empty or only white space** (Unicode `White_Space`): `card_gaps`. The connector sends no `card.update` for it: the sentence did not change, and the page already holds it.
7. **Too long**: a gap over `card_gap_chars`, then built words over `card_chars`; a change note over `card_change_note_chars`; "Something else" over `something_else_chars`: `input_too_large`.
8. **A file where none may go**: a file part under a card whose `files` is `false`, on "Something else", on a change, or more than `card_files_per_pass`: `card_file_not_allowed`. A file of another kind or over `card_file_bytes` is outside the Agent Card's `limits`: `input_too_large`, as today. The connector checks the file again when it fetches it, before the agent sees it (N22), and checks this rule again when a task that waited starts and when the owner approves it: a card whose file switch went off meanwhile ends the task `FAILED`, `card_file_not_allowed`, not resubmittable, before the agent sees anything ([task-lifecycle.md § Tasks in one context](task-lifecycle.md#tasks-in-one-context), the checks again at the start).

A note, a change note, "Something else" or an answer that is empty or only white space is invalid params (`-32602`), checked before rules 4 to 7: the page sends no text part for an empty note, and never sends the others empty. An answer to a question that breaks rule 5 or 7 is invalid params (`-32602`) with `input_hidden_text` or `input_too_large`, as a follow-up answer with tag characters is today.

[examples/card.vector.json](examples/card.vector.json) checks every rule from 2 to 8. `first_pass` and `free_text` check an empty note and rules 4 (the gap count) to 7. `sentence_revision` checks rule 4's record: `card.update`s sent to two friends, and a pass from one of them. `admission` checks rules 2, 3 and 8 against the cards of [examples/agent-card-extension.cards.valid.json](examples/agent-card-extension.cards.valid.json): a first pass with no `card`, a file under a card whose `files` is `false`, and a change naming a card that is unknown or no longer kept (the connector's own record, given in the case).

## Versions of a piece

A piece is the result of a card: the artifacts of its `COMPLETED` task. **A version is a follow-up task in the same conversation** (N23, today's follow-up, #174): "Ask for a change" sends a new task with the same `contextId`, linked to Version 1 by `referenceTaskIds` and `card.change_of`, both naming the **card ID**, which is Version 1's task ID. The engine records the card ID on every version and counts versions in order: a change admitted when the card has n versions is Version n + 1. A rejected change is not a version; an admitted change is, whatever it ends with (a change taken back with `CancelTask`, "Take it back", included). The count is the highest version the store keeps for the card, plus one, so a resubmission, which keeps its task's `version`, never moves it. Version 1 stays readable, and the versions of one card stay together after a restart: the number is kept in the task's record (C21).

The connector says which version a task is in the [Batonly task metadata](task-lifecycle.md#batonly-task-metadata), on its first event and in `Task.metadata` for its whole life, on every task to an agent offered as cards ("Something else" included):

| Field | Type | Meaning |
| --- | --- | --- |
| `card_id` | task ID | Version 1's task ID; on Version 1 itself, its own ID |
| `version` | integer ≥ 1 | Which version of the piece this task is |

Version n + 1 runs in the same conversation, so the agent still has the earlier versions and the friend's file in front of it (N22, N23). The agent gets the change note as the friend wrote it, after the connector's line naming the skill; nothing is built around it.

**A change that would start without the piece** (C21). A change is admitted against the task store; whether the agent program still has the conversation is known only when the change starts. So when a change starts, after any wait and after the owner's approval, the connector checks that it runs in the runtime conversation of its card's latest earlier task that reached the agent. It ends the change `FAILED`, `card_gone`, not resubmittable, before the agent sees anything, when the change would start in a fresh conversation: it is marked `context_restarted` (the friend's copy was reset; the owner switched "Ask me before each task" on after an earlier version, so the approved change may not join turns the owner never saw, [task-lifecycle.md § Auth-required](task-lifecycle.md#auth-required-b-approves); a context left for good after a lost turn), or it would run in another runtime conversation than the card's earlier versions (an earlier change moved the friend's context and was taken back before it ran). The page answers `card_gone` as at admission: it says so and offers to pass the card again. A change of a card none of whose earlier tasks reached the agent (Version 1 ended at its start, before the agent saw anything) ends the same way: there is no piece to change. Proposed (C21; N23 does not say): the other ways would be a change to nothing, or a guess at the piece.

## A question from the agent

On both agent programs the friend's side sees a question the same way: the task goes `TASK_STATE_INPUT_REQUIRED` with the question as its status message, and the friend answers in the same task ([task-lifecycle.md § Input-required](task-lifecycle.md#input-required-a-answers)). The friend never has to know which program the owner uses (C22).

- **Hermes** asks with `INPUT_REQUIRED` itself.
- **OpenClaw** is told, by Batonly's instructions for the shared agent and its copies (the connector's block at the top of each `AGENTS.md`), to start a question with Hermes's marker (`[INPUT_REQUIRED]`). The engine decides "a question" only with the marker check it already has for Hermes (`wire::misplaced_question`), unchanged, and runs the answer on in the same conversation. Hermes's short-question backstop (`wire::bare_question`) stays Hermes's only: on OpenClaw it would be a guess by question mark.
- **When the engine cannot be sure**, the task ends `COMPLETED` with the reply as the piece, and "Ask for a change" is how the friend answers. No third state, and no guess by question mark (N23).

## "Ask me before each task"

Built by C23. The switch is off to start. The connector reads it at every card, as it reads the skill switches ([connector.md § Switching skills on](../dev/connector.md#switching-skills-on-phase-2d-c19)), so the grant does not change with it ([grant.md § The grant at admission](grant.md#the-grant-at-admission-phase-2d)). With it on, every card and "Something else" of every friend is at least `ask`, so every first pass and every change waits in the owner's hand: `TASK_STATE_AUTH_REQUIRED`, `awaiting_provider_approval`, `waiting_on: "provider"` ([task-lifecycle.md § Auth-required](task-lifecycle.md#auth-required-b-approves)). The owner's approval view shows the built words, the note and the file.

- **"Pass to my agent"** starts it (`WORKING`). **"Decline"** ends it `REJECTED`, `approval_denied`. The decision box sends no note (Dee, 13 Dec; C47), so `detail` is the connector's fixed words. The engine's decline note stays in the protocol, unused by the box (N24); the older Approvals screen still offers one until C46 takes it out. The friend's page says "Sam declined." (N24).
- **No press within `card_approval_wait`** (`cards::CARD_APPROVAL_WAIT_S`, the grant at admission's `timeouts.approval_s`) ends it `REJECTED`, `approval_timeout`. The friend's page says "Sam didn't get to this card within a day, so it didn't go." with "Pass it again" (Dee, Q6, settled). The owner gets no new notice; the waiting notice goes away (N24, C23). Only a first pass gets that slip (`REJECTED`): an answer or the agent's own request that runs out also has `approval_timeout`, but ends `FAILED`, after the day or the card's wall clock, whichever is sooner, so "within a day" would be false for it (`ownerHandSlip` in the friend's page gives none).
- **Turning the switch off** changes only the switch, so the next card does not wait. A card already waiting stays in the owner's hand until pressed or until its deadline, which was fixed when it began to wait: **turning it off never starts a card the owner has not seen** (N24). Before it, the owner reads how many still wait (`cards_waiting`, [connector.md](../dev/connector.md#switching-skills-on-phase-2d-c19)).
- An answer to a question waits for the owner too while the switch is on, as today's `ask` makes every answer on an open task wait ([task-lifecycle.md § Auth-required](task-lifecycle.md#auth-required-b-approves); `skill_needs_approval` in the connector's `policy.rs`). An answer in a task that waited for the owner at its start waits too, even after the switch is off, as today. N24 does not say otherwise.

Without `<name>` the page's sentences read "your friend" (C33).

## Times on a card

Built in the engine and the friend's page model by C24 (#1425), for "Done in 3 minutes", "since 14:20", "Still with you" and "You can close this page." (N5, N9).

**The three times.** Every task to an agent offered as cards (a first pass, a change, "Something else") carries in the [Batonly task metadata](task-lifecycle.md#batonly-task-metadata), all on the owner's computer's clock, so a length never mixes two clocks:

| Moment | Field | When it is there |
| --- | --- | --- |
| The owner's computer received the pass | `received_at` | On the first event (the answer to the pass) and in `Task.metadata` for the task's whole life |
| The agent took it | `wall_clock_started_at` (every task has it) | Once the task has started; a resubmission keeps the first attempt's start |
| It came back | `ended_at` | On the event that ends the task and in `Task.metadata` from then on |

"Done in 3 minutes" is `ended_at` minus `wall_clock_started_at`. When the friend pressed "Pass" is the page's own: the `ts` of the envelope it sealed. A pass refused at admission carries none of these: it keeps no card ID, and its `REJECTED` is the immediate answer. A pass refused because sharing is paused (`sharing_paused`, C61) keeps no card ID either but carries `received_at` and `ended_at`, both the moment of the refusal, so the friend's page can tell it never started. A refused resubmission keeps its card, so it carries `received_at` and `ended_at`, both the moment of the refusal. `received_at` is each attempt's own: a resubmission (the friend's or the connector's) has a later one, while `wall_clock_started_at` keeps the first attempt's start, so "since" a card went over is read from its first attempt. The connector code is `orchestrator/card_times.rs`.

**Before the owner's computer answers** ("Still with you" or "Sam's agent has it"), the friend's page decides from what it has, in this order (`apps/friend-page/src/card/pass-wait.mjs`, C36 draws it):

1. Any answer from the owner's computer about the pass (the answer to the `SendMessage`, or any event of its task), or the relay's `acked` receipt: the owner's computer has it, for good.
2. The relay's `expired` notice for the pass, or the page's own clock at or past the envelope's `ts + ttl` plus 10 minutes (`CLOCK_GRACE_MS`) once the page has taken everything that waited for it at the relay: the card waited too long. The owner's computer refuses the envelope once its own clock is past `ts + ttl` plus 5 minutes ([envelope.md § Receiving](envelope.md#receiving), rule 6); the other 5 minutes cover the page's clock being behind the relay's. So both sides agree that it did not go. One case can still turn round: the owner's computer took the pass but never acked it before the relay's `expired` notice, and its answer comes later. The answer is the truth: the card moves to the owner's side, and the page stops offering "Pass it again" for it. The card stays in the friend's hand, front side up, with "Sam's agent was off for 3 days, so this card didn't go." and "Pass it again" (N5). Nothing reached the owner, so the owner is shown nothing.
3. The relay's `delivered` receipt: the owner's computer has it.
4. Otherwise it is still with the friend.

The wait is the pass envelope's own lifetime, 72 hours (`a2a.request` with `SendMessage`, [envelope.md § TTL](envelope.md#ttl)), not the relay's 14-day maximum (N5). Receipts are best effort and reach only a connected page ([relay.md § Receipts and notices](relay.md#receipts-and-notices)); a page that was closed learns from the answers waiting in its mailbox, which is why step 2 waits for them.

**Finding the cards again (N9).** A page opened again on the same device asks `ListTasks`, which answers only the tasks of the device that asks ([task-lifecycle.md](task-lifecycle.md)), and `GetTask` for a task of another device is `-32001`, task not found: a friend never gets another friend's cards. Each task comes with its status, its artifacts (the pieces), its card's times and its `contextId` (a card's versions share it). The connector keeps a task 30 days after it ended (O17), as N9 keeps a card in the browser; a refused one 24 hours. `ListTasks` gives the pieces' blob references as stored; a piece in a blob the relay has already let expire (`blob_max_ttl`, 7 days by default) comes back with `GetTask`, which uploads it again.

## Web pages a card read

Built by C73 (#1609): the back of a piece whose agent used the lookup tool says so in its last line, with the count, "Sam's agent read 2 web pages." (Dee).

- **The count** is C26's (`daemon/lookup_count.rs`): the tool tells the owner's connector each page it opened for an agent, never the address, and the page counts for the one task whose turn runs on that agent. The connector starts each task's count when the task starts working and finishes it when the task ends (`orchestrator/card_lookups.rs`). Every task on the agent is counted, not only cards. A task waiting for an answer (the friend's or the owner's) has no turn running, so a page opened meanwhile counts for the card beside it. A task that ended any other way than completed may still have its turn running (a stop not yet done), so for 10 minutes after its end (the turn-end grace) a page opened on its agent makes the cards there unknown rather than adding to one. A copy of the agent for one friend counts as the agent: on Hermes each copy's tool reports under the copy's own ID, and its pages count for the agent it is a copy of.
- **On the wire:** a card that ends `COMPLETED` with an exact count of at least one carries `web_pages`, an integer of at least 1, in the [Batonly task metadata](task-lifecycle.md#batonly-task-metadata): on the event that ends it and in `Task.metadata` from then on, so `GetTask` and `ListTasks` give it too. Example: `examples/payload-card.web-pages.valid.json`.
- **No member, no line.** A card that opened no page, one that did not complete, and one whose count is not known carry no `web_pages`, and its back has no web-pages line (never "read 0 web pages"). The count is not known when a page was opened while another task ran on the same agent, a copy of it included (Dee, ninth design handover; Sam, 15 Dec), and for a task that was already working when the owner's connector restarted (the counts live in memory only). What is left: a turn the agent program runs on past the 10 minutes after its task ended, or across a restart, is not seen, and a page it opens would count for a card running alone on that agent.
- **Only the number goes out.** The count holds no web address, page title, page text or search words, so none can reach the friend through it. The friend's page takes only a whole number of at least 1 and writes the line as plain text, with the owner's name it has from the link (`apps/friend-page/src/engine/wire.mjs` `webPagesOf`, `src/card/piece-strings.mjs` `webPagesLine`; "Your friend's agent read 2 web pages." with no name).

## Limits

Every card runs at most an hour and, where the owner's key pays, costs at most `ADMISSION_SPEND_USD`; there is no daily limit on cards (C28, #1429; Sam). The connector code is `policy.rs` (`card_wall_clock_ceiling`, `friends_card_limit`) and `orchestrator/card_limits.rs`.

- **The time:** a card (every task the connector admits to an agent offered as cards is one, [§ Passing a card](#passing-a-card)) gets at most `ADMISSION_WALL_CLOCK_S` (3600 seconds, kept in `daemon/invite_admit.rs`): the grant at admission and the grant offered after pairing both set it, and admission lowers a longer cap to it, whatever the grant allows; a card whose grant sets no wall-clock cap gets it instead of the connector's 4-hour ceiling, or the ceiling when that is lower. A card that runs out of it ends `FAILED` `cap_wall_clock`, with `params.code` `limit_time`. A card already open when the connector is upgraded keeps the cap it was given.
- **The cost:** set wherever the engine can hold it, and only there ([usage.md § Mode 1 caps](usage.md#mode-1-caps)). A card that reaches it ends `FAILED` `cap_spend`, with `params.code` `limit_cost`.
- A code the end already names (`friends_key_failed`, or one of its own) is kept. A card that reaches its turn cap (`cap_turns`) gets no code of its own.
- **No daily limit:** a friend's cards are bounded only by the cards at once the grant allows (two at admission), never by how many there were that day.

## Not decided here

These are other issues' and this document leaves hooks for them:

- **The friend's file at rest**: where it goes and when it is deleted are N22's, built by C25 ([c25-friend-file.md](../dev/phase2d-notes/c25-friend-file.md)); the wire carries it as today's blob part ([envelope.md § Blobs](envelope.md#large-payloads-and-blobs)).
- **The owner's control operations** that set a sentence and a card's file switch are connector operations, not wire messages; their names are registered once by C6 (#1407, PR 1572), in connector.md § Operations the later issues add. The file switch's are `card.files_on` and `card.files_off` (C25).
