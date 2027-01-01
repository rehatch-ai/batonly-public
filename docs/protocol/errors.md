# Error codes

One namespace across the layers. Codes are lowercase strings, dotted by layer for transport and document errors, and bare snake_case for task reasons. They are machine-readable; human text goes alongside in `message` or `detail` and is never parsed. New codes may be added within version 1 ([README.md § Versioning policy](README.md#versioning-policy)); a receiver that does not know a code treats it as the generic failure of its layer.

## Relay layer

In `{"op":"err","rid":…,"code":…,"message":…,"retry_after_ms":…}` frames ([relay.md](relay.md)).

| Code | When | Client action |
| --- | --- | --- |
| `relay.bad_request` | Malformed frame, unknown `op`, missing field; a push to the sender itself, an envelope already expired on arrival, `peers.allow` of the device itself, the peer limit reached | Fix; do not retry unchanged |
| `relay.unauthenticated` | Request before `auth` | Authenticate |
| `relay.auth_failed` | Bad signature, wrong nonce, stale `ts` | Check clock and key; reconnect |
| `relay.unsupported_version` | No common wire version | Upgrade |
| `relay.forbidden` | `h.from` is not the session's device; `blob.delete` by a reader that is not the uploader | Bug; do not retry |
| `relay.bad_signature` | Envelope signature does not verify | Bug; do not retry |
| `relay.clock_skew` | `h.ts` more than 15 min from relay time | An envelope that waited (sealed more than 14 min ago by the sender's clock): re-seal it with the same payload, `id` and `seq`, a fresh `ts`, and the same end ([envelope.md § Delivery semantics](envelope.md#delivery-semantics)); one sealed just now: the sender's clock is off, fix it. Other envelopes are pushed as usual |
| `relay.not_allowed` | Recipient has not allowed this sender, the `pair_token` is unknown, expired or used up, or the recipient is unknown (indistinguishable on purpose, [relay.md § push](relay.md#push)) | Stop; show "B has not paired with you or removed you" (while pairing: "this pairing link expired or was used up; ask for a new one"; while joining an invite: `invite.used_up`, [§ Invite](#invite-handshake-3)) |
| `relay.too_large` | Frame or ciphertext above limits | Move payload to a blob |
| `relay.rate_limited` | Sender over its rate limits (pushes, push bytes, `fetch`, `ack`, `pair.open`, de-dup entries, open streams per device on `stream.open`); also in answer to `auth` when the address has created too many new devices or the device has connected too often, followed by close 4008 | Wait `retry_after_ms`, then back off |
| `relay.mailbox_full` | Recipient's mailbox at quota | Wait `retry_after_ms`, then back off; keep in outbox |
| `relay.not_found` | Unknown, expired or deleted blob, or one this device may not read (#145: the relay does not say which) | Re-upload |
| `relay.quota_exceeded` | The device's blob quota (`limits.blob_bytes`, `limits.blob_items`) is used up (#12), or the relay's whole blob store is (#145); or, on `pair.open` with `kind: "invite"`, the device already holds 20 live invite tokens (Phase 2D, [relay.md § pair.open and pair.close](relay.md#pairopen-and-pairclose)) | Delete blobs the peer has fetched, or wait for some to expire; for invite tokens, wait for one to expire or close one (`invite.too_many_links`; the owner's computer closes a link's token when the owner stops it before anyone got in on it, C82); do not retry at once |
| `relay.internal` | Relay fault | Retry with backoff |
| `relay.unavailable` | Relay shutting down or overloaded; or, answering `auth`, a device the relay removed while it signed in ([relay.md § Browsers](relay.md#browsers), [§ Devices of the apps](relay.md#devices-of-the-apps-12-months)) | Reconnect with backoff (after a removal the device comes back as a new one) |
| `relay.stream_timeout` | On a `/v1/stream` connection (#22): no matching peer attached within `limits.stream_rendezvous_s` of `stream.open`, or a detached peer did not come back within `limits.stream_hold_s`. Sent with the `stream.open` `rid`, then close 1000. The same whether the peer is unknown, has not allowed this device or is simply not there ([relay.md § Streams](relay.md#streams-mode-3)); not a violation for 4008 | Open the stream again (with backoff); stop when the task or tunnel is gone |

## Envelope layer

Found by the recipient while [receiving](envelope.md#receiving). Reported back with an `envelope.error` payload only when the sender was authenticated (signature verified); otherwise logged and dropped. Every envelope is acked to the relay whatever the outcome.

| Code | When | Reply? | Sender action |
| --- | --- | --- | --- |
| `envelope.malformed` | Bad JSON, shape (including unknown or duplicate members), padding or payload | if authenticated | Bug |
| `envelope.unsupported_version` | `h.v` or payload `v` not supported | if authenticated | Use a version the peer advertised |
| `envelope.unsupported_alg` | `h.alg` is not an algorithm this device supports (only `x25519-blake2b-xchacha20poly1305` in v1); checked before decrypting | if authenticated | Seal with an algorithm the peer supports |
| `envelope.misrouted` | `h.to` is not this device | no | Bug |
| `envelope.unknown_sender` | Not paired and no pairing session open | no | Pair first |
| `envelope.bad_signature` | Signature fails | no | — |
| `envelope.expired` | Past `ts + ttl` | if authenticated | Resend as a new envelope if still relevant |
| `envelope.from_future` | `ts` more than 5 min ahead | if authenticated | Fix clock |
| `envelope.replay` | `(from, id)` already seen | never (normal at-least-once) | — |
| `envelope.stale_key` | `rkid` unknown or retired | yes, with `identity.update` | Re-seal to the new key in a new envelope |
| `envelope.decrypt_failed` | AEAD fails, or `epk` gives an all-zero shared secret | yes | Bug or tampering; alert |
| `envelope.unknown_type` | Payload `type` unknown | yes | Feature not supported by peer |

## Documents

Reported with `envelope.error`, `ref` naming the envelope that carried the document, except `pair.bad_proof`, which is never replied to.

| Code | When |
| --- | --- |
| `grant.bad_signature` | Grant JWS fails, or `kid` is not the provider |
| `grant.invalid` | Schema failure, `requester` is not the receiver, or revision not higher |
| `card.bad_signature` | Agent Card JWS fails ([agent-card.md § Signing](agent-card.md#signing)) |
| `card.invalid` | Extension fields inconsistent with the grant or the sender |
| `usage.bad_signature` | Usage record JWS fails |
| `usage.invalid` | Record for an unknown task, or totals decreasing for the same task |
| `pair.bad_proof` | Pairing proof fails (logged only; no reply, [pairing.md § Handshake](pairing.md#handshake)) |

## Pairing

Found during pairing or re-verification ([pairing.md § Aborts and timeouts](pairing.md#aborts-and-timeouts), [§ One joiner per link](pairing.md#one-joiner-per-link), [§ Re-verifying an existing pair](pairing.md#re-verifying-an-existing-pair)). Never sent as `envelope.error`: they are logged, and where a column says so, told to the peer in `pair.decline {reason}` or `pair.verify.result {result}`.

| Code | When | Told to the peer | User sees |
| --- | --- | --- | --- |
| `pair.bad_commitment` | The revealed nonce does not open the commitment; or one session receives a second commitment or nonce that differs from the first. (A `pair.nonce` from a device other than the link's inviter, or with another session's `token`, is ignored and logged, not this error.) | `bad_commitment` | Pairing: "Pairing failed: the other device's check did not pass. Ask for a new link." Re-verification (on the responder once its nonce went out; the pair is flagged unverified), at the terminal: "The check failed. <name> is no longer checked, and nothing new is sent to it until a check passes." (A) or "The check failed. <name> is paused and can pass no cards until a check passes." (B) An incomplete re-verification is `pair.verify_incomplete`, not this |
| `pair.reveal_timeout` | Pairing: no `pair.reveal` within 2 minutes of the relay accepting the `pair.nonce` push | `reveal_timeout` | "The other device did not finish. Ask for a new link." |
| `pair.verify_incomplete` | Re-verification, on the responder: it sent its nonce and the session ended without a valid reveal (none within 2 minutes of the nonce push being accepted, cancelled by the initiator, or ended any other way). Counts against the 3-per-day limit | `incomplete` | At the terminal: "The check was cut off before it finished. <name> is no longer checked, and nothing new is sent to it until a check passes. Try again when both devices are on." (A; on B "<name> is paused and can pass no cards until a check passes" in its place). The pair is flagged unverified |
| `pair.link_leaked` | A second device's `pair.request` passed the proof check before any joiner was accepted; the session ends for every joiner | `link_leaked` | "More than one device answered this link, so it may have leaked. Nothing was paired. Make a new link and share it in person or over a channel you trust." |
| `pair.unsupported_version` | A pairing link's `v` is not one this device implements: 2, and 3 on a device that implements [invite.md](invite.md) (local; nothing is sent) | — | `v` 1: "This link was made by an older version of Batonly. Ask <name> to update Batonly, then send a new link." Higher: "This link needs a newer version of Batonly. Update Batonly, then open the link again." |

`pair.bad_proof` is listed under [Documents](#documents).

## Invite (handshake 3)

Phase 2D (#1406): getting in on an invite link ([invite.md](invite.md)). The relay's part (C7) and the owner's codes of making and stopping a link (C12) are built; the shared core gives the friend's side its outcome codes and the owner's side the codes of its checks on a request (C8, `batonly_core::pairing::invite::Outcome` and `RequestRefusal`), except `invite.app_only` (C30). The owner's connector answers and logs a request (C13); `invite.not_admitted` is logged for a signed envelope of another type from a device not admitted, while this computer keeps an invite record (without one, nothing from an unpaired device is opened at all, as before). It does not tell `invite.wrong_handshake` from `invite.unknown_link`: six-word sessions run in their own process (`batonly pair`), not in the connector, so a request whose token names one finds no invite record and is logged `invite.unknown_link`, dropped unanswered all the same. The rest is specified, not built yet (C14, C33, C39). Never sent as `envelope.error`. The Batonly app's own refusals of a pasted link, made before anything is sent (`invite.not_a_link`, `invite.six_word_link`, `invite.own_link`, `invite.other_relay`), are listed in [ui-contract.md § 2.2.2](../dev/ui-contract.md) (C53). On the owner's side (I) they are logged, never with the link's secret, and where a column says so, told to the device in `invite.decline {reason}` or `pair.remove {reason}`; on the friend's side (J) they are local outcomes. `<name>` is the owner's name; without one the friend's page says "your friend". Sentences marked with an issue are worded there, not here.

| Code | Side | When | Told to the device | The person sees |
| --- | --- | --- | --- | --- |
| `invite.bad_proof` | I | The request proof does not verify ([invite.md § Receiving a request](invite.md#receiving-a-request), check 3) | Nothing: never answered | Nothing |
| `invite.wrong_handshake` | I | An `invite.*` message whose `token` names a six-word session, or a `pair.*` handshake message on an invite link | Nothing | Nothing |
| `invite.unknown_link` | I | An `invite.request` whose `token` names no invite record on this computer (deleted at expiry, or never made here); also the owner's `invite.stop` naming a link this computer does not hold (C12) | Nothing | Nothing; for `invite.stop`, the owner: "this computer has no such invite link: it ran out, or it was made on another computer" |
| `invite.already_paired` | I | An `invite.request` from a device that already holds a pair with this computer made by another link or by the six words (the holder of this link is answered as [invite.md § The owner's answer](invite.md#the-owners-answer), row 4, says) | Nothing | Nothing |
| `invite.not_admitted` | I | Any envelope but `invite.request` from a device this computer has not admitted, whatever token carried it at the relay; also everything from a removed or pushed-out device ([invite.md § Not admitted](invite.md#not-admitted-n4)) | Nothing: dropped unanswered | Nothing |
| `invite.relay_too_old` | I | The relay refused the invite token's `pair.open` with `relay.bad_request` while the two clocks are within `clock_slack`: it predates invite links. No link is made | — | The owner: "The Batonly server this computer uses needs an update before invite links work. No link was made." (C12) |
| `invite.too_many_links` | I | The relay refused the invite token's `pair.open` with `relay.quota_exceeded` (20 live). No link is made | — | The owner: "This computer already has 20 invite links at the Batonly server that have not run out, which is the most at once. No link was made. A link runs out 24 hours after it was made. To make room now, stop a link that nobody has used: `batonly invite stop`. A link that someone got in on counts until it runs out, stopped or not." (C12; C82, Dee, 16 Dec 2026). The app keeps its own sentence and "Wait for one to run out, then make a new one.": it has no list of links and cannot stop one |
| `invite.clock_off` | I | The owner's clock is so far off the relay's that the link would have run out at the relay already (nothing is sent), or the relay refused the token (`relay.bad_request`) while the two clocks are more than `clock_slack` apart; no link is made. The sentence does not say the clock caused the refusal: a relay that predates invites answers `invite.relay_too_old` once the clock is right. With the clocks within `clock_slack`, `relay.bad_request` is `invite.relay_too_old` (C12, C13) | — | The owner: "This computer's clock is more than 5 minutes off the Batonly server's. No link was made. Set the date and time right, then make the link again." |
| `invite.not_connected` | I | `invite.make` found no relay connection within 30 seconds, or the connection is to another relay than the link would name. No link is made | — | The owner: "The connector could not reach the Batonly server just now, so no link was made. Try again in a moment; if it keeps happening, check this computer's internet connection." (C12) |
| `invite.relay_refused` | I | The relay refused the invite token's `pair.open` with another code (such as `relay.rate_limited`). No link is made | — | The owner: the relay's code and "no link was made. Try again in a moment" (C12) |
| `invite.not_kept` | I | The owner's computer could not keep the invite record or its secret. No link is made | — | The owner: why (C12) |
| `invite.stopped` | I | A stop of every link ran while `invite.make` was making one: that link is withdrawn and not handed out | — | The owner: "the link was stopped while it was being made, so it was not shown; make a new one if you still need it" (C12) |
| `invite.link_gone` | I | `invite.link` for a link already handed out, or one nobody took within 60 seconds (it is deleted then) | — | The owner: "this link was handed out already, or nobody took it in time; make a new one" (C12) |
| `invite.link_used` | I and J | A device other than the holder asked on a spent link | `link_used` | J: the screen of `invite.used_up`, title "This link no longer works" and "Ask <name> for a new one." (C39: a used link and a browser that lost its key look the same to the page) I: a notice that someone tried a used link, naming the device that holds it, with "Remove" (C14: the event `invite.refused {reason: link_used}` names the holder and its kind, never the device that tried; ui-contract.md § 5.4) |
| `invite.link_withdrawn` | I and J | A device other than the removed holder asked on a withdrawn link | `link_withdrawn` | J: title "<name> took this link back" and "Ask <name> for a new one if you need it." (C39) |
| `invite.removed` | I and J | The device the owner removed asked on the link it held | `removed` | J: title "<name>'s agent isn't lent to you any more" and "Ask <name> for a new link if you need it." (C39; also after a `grant.revoke`) |
| `invite.link_expired` | I and J | A request read at or after the link's `expires_at` by the owner's clock; on J also when `expires_at` has passed by its own clock (nothing is sent) | `link_expired` | J: title "This link has run out" and "Ask <name> for a new one." (C39) |
| `invite.agent_busy` | I and J | The agent serves one friend at a time and someone else holds it (C17). The link is not spent | `agent_busy` | J: "<name>'s agent is lent to someone else right now. <name> has a notice about it. Open this link again later." I: the notice of C17 |
| `invite.replaced` | I and J | The link moved to another device before this one passed a card ([invite.md § A second device](invite.md#a-second-device-n3)) | `pair.remove {reason: "replaced"}` | J: title "This link was opened on another device", no sentence, with "Use it here" (C39; the button is C14's). I: a notice for each swap, replacing that link's earlier one (C14: the event `invite.replaced`, naming only the device now in, with what the device pushed out had passed; ui-contract.md § 5.4) |
| `invite.used_up` | J | The relay refused the `invite.request` push with `relay.not_allowed`: the token's uses are gone (or it expired) | — | Title "This link no longer works" and "Ask <name> for a new one." (C39) |
| `invite.bad_accept` | J | The accept proof does not verify, its `name` differs from the link's, or the owner's key differs from the link's. Nothing is saved | — | C39 |
| `invite.app_only` | J | The friend's page was given a link whose relay is not the hosted relay. Nothing is sent | — | "This link only works in the Batonly app. Ask <name> how to get it." |
| `invite.six_words_on` | I | `invite.make` while "Always check new people with six words" is on, or turned on while the link was being made (that link is withdrawn and not handed out). No link is made; new people get in with the six words (C15) | — | The owner, in the terminal, two lines (Dee): "No invite link was made, because "Always check new people with six words" is on." and "To let someone in, run batonly pair show and compare the six words with them." In the app, where a copied link would be confirmed: "No link was copied, because "Always check new people with six words" is on." (`NO_LINK_COPIED_SIX_WORDS_ON`; no screen makes a link yet, C44 shows it) |

## A2A JSON-RPC errors

Returned in `a2a.response` when a request cannot be processed at all. A2A v1.0 codes; Batonly puts `{"code": "<task reason>", "reason": "<same>"}` in `error.data` when one applies: `code` is the field, and `reason` mirrors it for one release (#399). A reader takes `code` first when it is a string, then `reason`; a `code` that is a string but not code-shaped is no reason and `reason` is not read in its place.

| Code | A2A name | Batonly use |
| --- | --- | --- |
| `-32700`, `-32600` | Parse error, invalid request | Malformed `rpc` |
| `-32601` | Method not found | Unknown method name |
| `-32602` | Invalid params | Bad params; message to a task in `AUTH_REQUIRED` (`awaiting_provider_approval`); follow-up after revocation (`grant_revoked`); follow-up answer with Unicode tag characters (`input_hidden_text`); follow-up from a pair B holds unverified (`peer_unverified`) or whose pinned encryption key B can't use (`peer_key_unusable`); on an agent offered as cards (Phase 2D), the shapes card.md refuses as malformed and an answer over `card_answer_chars` ([card.md § Passing a card](card.md#passing-a-card)) |
| `-32603` | Internal error | Connector fault |
| `-32001` | TaskNotFoundError | Unknown task, or another device's task |
| `-32002` | TaskNotCancelableError | `CancelTask` on a terminal task |
| `-32004` | UnsupportedOperationError | Streaming, push config, other unsupported methods |
| `-32005` | ContentTypeNotSupportedError | Output modes or file types the agent cannot produce or accept |
| `-32008` | ExtensionSupportRequiredError | Request without `https://batonly.ai/ext/task/v1` in `extensions` |
| `-32009` | VersionNotSupportedError | `a2a_version` other than `1.0` |

## Task reasons

`reason` in the Batonly task metadata ([task-lifecycle.md § Batonly task metadata](task-lifecycle.md#batonly-task-metadata)). "Resubmittable" is the default `resubmittable` value on `FAILED`; the connector may set it false when caps or the grant no longer allow another attempt.

| Reason | A2A state | Resubmittable | Set by | Meaning |
| --- | --- | --- | --- | --- |
| `awaiting_provider_approval` | `AUTH_REQUIRED` | — | connector | Waiting for B to approve (`waiting_on: provider`) |
| `awaiting_requester_input` | `INPUT_REQUIRED` | — | connector | Agent asked A a question (`waiting_on: requester`) |
| `grant_unknown` | `REJECTED` | — | connector | No such grant for this sender |
| `grant_revoked` | `REJECTED` / `CANCELED` | — | connector | Grant revoked (new task rejected; running task canceled) |
| `grant_expired` | `REJECTED` | — | connector | Past `expires_at` |
| `grant_outdated` | `REJECTED` / `FAILED` | false | connector | (Decided, #425; applies once per-requester instances ship, [instances.md § 6.1](instances.md#61-wire-additive-within-v1-proposed)) Modes 1 and 2 only. `REJECTED`: the task names a grant revision from before the agent's `isolation` changed between `per_requester` and `shared`, or is A's resubmission of a task admitted before a change to `shared`. `FAILED` (`resubmittable: false`): a task that had not started when the agent changed to `shared`. No reason params. B sends the current grant and card first. A never resends it by itself: the privacy terms changed, so A's user sends it again knowingly, as a new task under the new card |
| `agent_not_shared` | `REJECTED` | — | connector | Agent not in the grant |
| `skill_denied` | `REJECTED` | — | connector | Skill is `never`, or an unlisted skill and `default_skill_policy` `never`; or, in Modes 1 and 2, a skill the runtime loads for the agent is `never` under the grant, whatever skill the task names or none (#427, [grant.md § Plain chat](grant.md#plain-chat)) |
| `plain_chat_denied` | `REJECTED` | — | connector | No skill named, and the plain-chat policy itself (`plain_chat`, else `default_skill_policy`) is `never`; a loaded skill that is `never` gives `skill_denied` instead ([grant.md § Plain chat](grant.md#plain-chat), #444). Precedence ([task-lifecycle.md § Admission](task-lifecycle.md#admission), rule 3): the task's own policy is checked first (`plain_chat_denied`), then the loaded skills (`skill_denied`). No params. An older A that does not know this reason shows a generic refusal |
| `card_needed` | `REJECTED` | — | connector | A first pass under a skill that is a card carries no `card`: a client that predates cards sent free text under a card's name |
| `card_gaps` | `REJECTED` | — | connector | The card's sentence changed after the `card_revision` the pass names (the connector keeps that record per grant and card, card.md rule 4), the number of gaps does not match the sentence the connector holds now, or a gap is empty or only white space. For the first two the connector sends this friend's current Agent Card (`card.update`) first; for an empty gap it sends none (card.md rules 4 and 6) |
| `card_file_not_allowed` | `REJECTED` / `FAILED` | false | connector | A file part under a card whose file switch is off, on "Something else", on a change, or more than one (`REJECTED`); or the card's file switch went off while the task waited, found when it starts or when the owner approves it (`FAILED`) |
| `card_gone` | `REJECTED` / `FAILED` | false | connector | "Ask for a change" names a card that is not this friend's in this context, or whose conversation is no longer kept (`REJECTED`); or the change would start without its card's conversation, found when it starts ([card.md § Versions of a piece](card.md#versions-of-a-piece), `FAILED`). The page offers to pass the card again |
| `skill_unknown` | `REJECTED` | — | connector | Agent has no such skill, or cannot load it for the requested mode (#427) |
| `mode_not_allowed` | `REJECTED` | — | connector | Mode not in grant or card |
| `caps_exceed_grant` | `REJECTED` | — | connector | A asked for more than the grant allows |
| `caps_missing` | `REJECTED` | — | connector | Mode 2 without `spend_usd` |
| `credential_missing` | `REJECTED` | — | connector | Mode 2 without a usable key |
| `mode3_mismatch` | `REJECTED` | — | connector | Mode 3 task whose `mode3` block is missing or not consistent with the Agent Card: image digest, platform, resources, egress or `keep_s` ([task-lifecycle.md § Admission](task-lifecycle.md#admission), rule 4a; [mode3.md § 6](mode3.md#6-admission-bs-connector)) |
| `mode3_not_own_device` | `REJECTED` / `CANCELED` | — | connector | Mode 3 runs only between a person's own devices (Mode 3A, [mode3.md § 14](mode3.md#14-mode-3a-own-devices-and-mode-3b-reserved)), and B, which treats the pair with A as verified, does not have it marked as own-device ([pairing.md § Own devices](pairing.md#own-devices)). A new Mode 3 task is rejected ([mode3.md § 6](mode3.md#6-admission-bs-connector), rule 4, second part); when B's user withdraws the mark, B's open Mode 3 tasks from that device are canceled with it, running ones included. A pair B does not treat as verified, or whose key B can't use, gets `peer_unverified` or `peer_key_unusable` instead. The grant, the pairing and Modes 1 and 2 are unaffected. A sends the task again in Mode 3 once the pair is marked on B. A's app offers and sends Mode 3 only when it holds the pair as own-device and B's latest verified card has `own_device: true` in its Mode 3 entry (otherwise its local `mode3_needs_own_device`), so A normally sees this reason only when B's mark changed after the card A holds was issued |
| `starter_used_up` | `REJECTED` | — | connector | A no-key Mode 1 task to an A-paid agent whose starter allowance for this requester is used up; the grant has no other payer for a task without A's key ([starter-tasks.md § 6](starter-tasks.md#6-out-of-allowance-fallback)). No params. A offers to send it again with A's key |
| `starter_unavailable` | `REJECTED` | — | connector | A task that would be a starter task, but B's side can't fund it now: today's starter budget is reached, B paused starter tasks, has no starter key, or B's starter key failed, or the requester waits out the churn bound after repeated refunds ([starter-tasks.md § 3.2](starter-tasks.md#32-reservations), [§ 7](starter-tasks.md#7-abuse-and-bs-exposure)). No params |
| `concurrency_limit` | `REJECTED` | — | connector | Too many open tasks under this grant; for a Mode 3 task also too many open Mode 3 tasks on the connector in all (`[mode3] max_concurrent`) or from this requester (`[mode3] max_per_peer`), counted across every grant ([task-lifecycle.md § Admission](task-lifecycle.md#admission), rule 7) |
| `input_too_large` | `REJECTED` | — | connector | Inline text over 32 KiB, `raw` parts, or files outside the Agent Card's `limits` (count, `max_file_bytes`, `max_total_file_bytes`, `file_media_types`, or files to an agent that takes none), or files whose file turns (`file_turn_bytes`) would use up the task's `turns` cap. On an agent offered as cards (Phase 2D), also a gap, the built words, a change note or "Something else" over card.md's limits ([card.md § What the connector refuses](card.md#what-the-connector-refuses), rule 7) |
| `input_hidden_text` | `REJECTED` / `FAILED` | false | connector | A `text` part, `data` part, file name or media type holds Unicode tag characters (U+E0000–U+E007F), which hide text from B (`REJECTED`, [task-lifecycle.md § Admission](task-lifecycle.md#admission), step 9); or an attached file's UTF-8 contents do, found when the connector fetches it before the runtime gets anything (`FAILED`). A follow-up answer with them gets `-32602` with this reason. On an agent offered as cards (Phase 2D), also any character card.md refuses in a gap, a note or "Something else" ([card.md § The characters a friend may send](card.md#the-characters-a-friend-may-send)); an answer with one gets `-32602` |
| `approval_denied` | `REJECTED` (before start) / `FAILED` | false | B | B declined. The status message and `detail` are B's note when B wrote one (at most 500 characters, plain text; [task-lifecycle.md § Auth-required](task-lifecycle.md#auth-required-b-approves)), else the connector's fixed text |
| `approval_timeout` | `REJECTED` (before start) / `FAILED` | true | connector | B did not answer in time |
| `not_resubmittable` | `REJECTED` | — | connector | Resubmission of a task that was not resubmittable, or whose wall-clock cap (counted from the first attempt's start, after any lowered ceiling) has run out, or a version of a card that moved on: another version of it is open, or a later one was admitted ([card.md § Passing a card](card.md#passing-a-card), C21) |
| `canceled_by_requester` | `CANCELED` | — | A | A canceled |
| `canceled_by_provider` | `CANCELED` | — | B | B stopped this one task (`batonly connector stop`, or the desktop app's Stop) |
| `sharing_paused` | `REJECTED` / `CANCELED` | — | B | B paused sharing ("Stop sharing now", `batonly connector pause`): a new task is rejected until B resumes, and every task open when B paused is canceled. The grant and the pairing are kept. A canceled or rejected task is not resubmittable: A sends it again as a new task once B resumes. Also the end of a task that never started because the shared agent's lockdown refused the runtime at its start (C61): `CANCELED`, with no `wall_clock_started_at`; the reason carries nothing of the lockdown |
| `peer_unpaired` | `CANCELED` | — | connector, A's app | On B: A unpaired (`pair.remove`); B revoked A's grant. On A (A-local): A unpaired B, or B's `pair.remove` arrived; A's open tasks to B end with it, since A can no longer follow them ([pairing.md § Unpairing](pairing.md#unpairing)). When B sends it (`CANCELED`), A doesn't take it as its own A-local outcome: it records A's own unpairing (`reason_params.by: "self"`); on any other state A ignores it |
| `peer_key_rotated` | `CANCELED` | — | connector, A's app | On B: A rotated its device key; B revoked the old key's grant and waits for B's re-check of the new safety code. On A (A-local): B rotated its device key; A's open tasks to the old key end with it ([pairing.md § Key rotation](pairing.md#key-rotation)). When B sends it (`CANCELED`), it means A rotated: A records that (`reason_params.by: "self"`), never "B's safety code changed"; on any other state A ignores it. A also ignores `undelivered`, `request_refused`, `connector_fault`, `mode3_needs_own_device` and `send_abandoned` from B. **B never sends it for its own device-key rotation** (#279): A would read it as "A rotated". B sends `provider_key_rotated` and `provider_rotating` instead |
| `provider_rotating` | `REJECTED` | — | connector | (#279; sent by B since PR 2, read by A since PR 5) B's connector is rotating its own device key ([provider-key-rotation.md](provider-key-rotation.md)): from step 3a, when it stops serving, until its start-up under the new key clears the stop, admission refuses every new task with it. Which code admission gives after the stop is cleared while the start-up's provider guard still holds is TBD in PR 3. Not resubmitted automatically. Read by A, which takes it as sent (it is not in A's `A_ONLY` list), never sends the task again by itself, and says to send it again later; an older A that does not know it shows a generic refusal. No params |
| `provider_key_rotated` | `CANCELED` | — | connector | (#279; sent by B since PR 2, read by A since PR 5) B's connector is rotating its own device key ([provider-key-rotation.md](provider-key-rotation.md)). Sent by B for every task it ends because of that rotation: running tasks at step 3a (which also ends Mode 3 attempts and tears down their tunnels and streams), approvals waiting at B, queued context messages and starter tasks, and every task still open at a start with the rotation's `serving_stopped` set (step 3c). It is also the revocation reason of the old grants B revokes with its old key (step 6a), mapped through the connector's `cancel_reason` so their tasks end with this code, not `grant_revoked`. Read by A, which records it as B's doing (`reason_params.by: "peer"`) and notifies; it is not in A's `A_ONLY` list, and an older A shows it as a plain cancel. On A the same tasks may also end with A's own `peer_key_rotated` when A applies B's rotation; whichever comes first is the task's reason |
| `peer_unverified` | `REJECTED` / `CANCELED` / `FAILED` | — | connector | The pair is unverified on B: a re-verification failed or did not finish on B, B's user said the words don't match, or A's device key rotated and B has not re-verified the new key ([pairing.md § Re-verifying an existing pair](pairing.md#re-verifying-an-existing-pair)). A new task is rejected; an answer to a task's question is refused (`-32602` with this reason); a task waiting for B's approval or to start is canceled instead of started; an answer already waiting for B's approval is refused when B approves it (the task ends `FAILED`). When B's user said the words don't match, or a reveal did not open its commitment on B, B also cancels the pair's open tasks with it. Mode 3: every open Mode 3 task from that device ends with this reason, running ones included, whenever B stops treating the pair as verified, not only when B's user said the words don't match ([mode3.md § 14.2](mode3.md#142-the-own-device-mark)). The grant is kept. A sends the task again once a re-verification matches |
| `peer_key_unusable` | `REJECTED` / `CANCELED` / `FAILED` | — | connector | B holds a pin of A whose encryption key can't be used (stored by an earlier build; no new pin can hold one), so nothing can be sealed to A: a new task is rejected; an answer to a task's question is refused (`-32602` with this reason); a task waiting for B's approval or to start is canceled instead of started; an answer already waiting for B's approval is refused when B approves it (the task ends `FAILED`, not resubmittable). B records it but can't send it then. A sees it later: the stored task keeps the reason, and once A's key works again on B, A's reconciliation `GetTask` (or a repeated `SendMessage` with the same `messageId`) returns it, and A shows it as the task's end reason. Planned (A's app, batonly1's branch), not built yet: for `REJECTED` or `CANCELED`, "{peer} couldn't use this computer's encryption key, so this task never ran. That's fixed now, so you can send it again."; for `FAILED` (the task ran before its answer was refused), "{peer} couldn't use this computer's encryption key, so your answer wasn't taken and the task stopped. That's fixed now: send it again." (A also flags the pair from its own side if its own pin of B is bad: `peer_key_unusable` in A's app is also A's command code.) It clears when A sends a valid newer key or the two pair again. Mode 3: every open Mode 3 task from that device ends with this reason, running ones included, as soon as B finds the pin unusable ([mode3.md § 14.2](mode3.md#142-the-own-device-mark)) |
| `interrupted` | `FAILED` | true | connector | Lost to a restart of B's machine, connector or runtime |
| `runtime_not_ready` | `FAILED` | true | connector | Runtime answered before it could run turns (empty `COMPLETED` during warm-up) |
| `runtime_error` | `FAILED` | true | runtime | The runtime failed the task |
| `sign_in_required` | `FAILED` | true | runtime | The boxed agent's owner sign-in is missing, empty or unusable. The owner signs in again before tasks can run |
| `runtime_rate_limited` | `FAILED` | true | runtime | Runtime's own rate limit (OpenClaw `-32000`, HTTP 200) persisted past retries |
| `runtime_response_too_large` | `FAILED` | true | connector | Reply over the runtime's limit (OpenClaw 1 MiB); ask for a file instead |
| `runtime_unavailable` | `FAILED` | true | connector | Runtime not running or not reachable on loopback |
| `context_busy_timeout` | `FAILED` | true | connector | The task waited `SUBMITTED` behind an earlier task in its context and never ran: longer than that task can run by B's settings, counted from its start, or 72 hours in all ([task-lifecycle.md § Tasks in one context](task-lifecycle.md#tasks-in-one-context)) |
| `sandbox_unavailable` | `FAILED` | true | connector | Mode 3: A's sandbox could not be reached: no `tunnel.offer` within the start window, the stream detached for 60 s during a turn, A reported the sandbox lost, or the SSH connection kept failing. With `side_effects_possible: true` once a turn ran. B never resubmits it by itself; A's app may, on wake ([mode3.md § 5](mode3.md#5-when-as-machine-sleeps)) |
| `reply_withheld` | `FAILED` | false | connector | **Dormant, not promised:** the reply check (#846) was cut on 2026-12-01 ([scope.md](../dev/scope.md)), so B never sends this code. Kept because the merged code knows it: it was for a reply the check withheld (fixed detail, no skill name, class or span), and A never resubmits it, whatever `resubmittable` says |
| `reply_check_unavailable` | `FAILED` | true | connector | **Dormant, not promised:** the reply check (#846) was cut on 2026-12-01, so B never sends this code. It was for a reply not delivered because the check could not run (fails closed). Send again |
| `input_timeout` | `FAILED` | true | connector | A did not answer `input-required` in time |
| `cap_spend` | `FAILED` | false | proxy | Spend cap reached |
| `cap_wall_clock` | `FAILED` | false | connector | Wall-clock cap reached |
| `cap_turns` | `FAILED` | false | proxy | Turn cap reached |
| `key_limit` | `FAILED` | false | proxy | OpenRouter key limit (backstop) hit |
| `key_expired` | `FAILED` | true | proxy | A's key expired and no renewal arrived |
| `key_revoked` | `FAILED` | true | proxy | A's key was revoked or disabled |
| `upstream_budget` | `FAILED` | true | proxy | Provider account or workspace budget exhausted |
| `mode3_needs_own_device` | none or `CANCELED` (A-local) | — | A's app | A offers and sends Mode 3 only when both are true ([mode3.md § 14.2](mode3.md#142-the-own-device-mark)): A holds the pair with B as own-device, and B's latest verified card has `own_device: true` in its Mode 3 entry. This is A's reason when either is not: A's user has not marked the pair, A stopped holding it (the mark withdrawn or cleared, the pair no longer verified, its key unusable), or B's card does not say B has marked it. As a task's outcome: a Mode 3 task that was queued or waiting on A (not yet sent, or waiting for A's sandbox approval) when either stopped being true ends with it, nothing sent and no key minted; and an open Mode 3 task A cancelled because A stopped holding the pair (as its user's cancel; A also closes its tunnel ends and destroys its sandboxes) has it as A's own outcome. B never sends this reason |
| `undelivered` | none (A-local) | — | A's app | The relay expired A's request before B fetched it; no task exists on B. Also A's outbox giving a request up before the relay took it (`params.cause`: `waited` or `refused`, or `rotated`: A changed its own device key before the relay took it, so what the old key sealed can't be sent any more; the user sends it again once B has re-checked A's new safety code), when the request was never pushed or every push of it was answered |
| `request_refused` | `REJECTED` (A-local) | — | A's app | B's connector answered A's `SendMessage` with a JSON-RPC error ([A2A JSON-RPC errors](#a2a-json-rpc-errors)) other than `-32603`, so no task exists on B. `reason_params`: `rpc_code` (B's JSON-RPC code) and `cause` (the task reason in B's `error.data`, or null). B never sends this reason; A does not take it from B |
| `connector_fault` | none (A-local) | true | A's app | B's connector failed taking A's request (`-32603`), so no task exists on B; A may send it again. B never sends this reason; A does not take it from B |
| `send_abandoned` | `CANCELED` (A-local) | — | A's app | A's outbox gave up a queued Mode 3 request (`params.cause`: `waited`, it could not be sent in time; `refused`, the relay or B's computer kept refusing it; `rotated`, A moved to a new device key before it could confirm the send: B ends the task once it accepts A's new safety words, and if it does not, the task may still run there; send it again once B has re-checked A's new safety words) after a push of it got no answer, so the relay, and B, may hold it ([mode3.md § 14.2](mode3.md#142-the-own-device-mark)). It is not `undelivered`, which says B never saw it: A sends a cancel by its message ID and ends the task canceled; the user sends it again as a new task. The predecessor of a resubmission stays resubmitted and is not offered again, since B may hold this attempt. A's app notifies. B never sends this reason; A does not take it from B |
| `task_id_too_long` | `FAILED` (A-local) | false | A's app | A holds the task under an ID longer than it takes (256 bytes; only a task stored by an earlier build of A's app can have one). A ignores what names such an ID, so it ends the task itself ([task-lifecycle.md § Results](task-lifecycle.md#results-files-and-usage)). B never sends this reason; A does not take it from B |
| `plain_chat_not_allowed` | none (A-local) | — | A's app | A's own refusal of a send with no skill when the agent's plain-chat policy is `never` and the auto-pick rule finds no skill (#444, [grant.md § Plain chat](grant.md#plain-chat)); nothing is sent. Not a wire code: A also shows it for a task B rejected with `plain_chat_denied` (a grant on A older than B's). B never sends it. Plain words for the reason table: "The other computer doesn't take plain questions for this agent. Choose a skill and send again." |

On a starter task ([starter-tasks.md § 4.4](starter-tasks.md#44-the-session)), errors on B's starter key pass through to the agent and fail the turn `runtime_error`, as on any Mode 1 task ([usage.md § Mode 1 caps](usage.md#mode-1-caps)); `key_limit`, `key_expired`, `key_revoked`, `upstream_budget`, `credential_missing` and `caps_missing` never occur. A turn that ends after a 413 `request_over_cap` with no call charged since ends the task `cap_spend`, as in Mode 2.

Proxy reasons also appear as `error.code` in the proxy's HTTP 403 body to the agent ([usage.md § Cap enforcement](usage.md#cap-enforcement)).

## Connector warnings (B only)

Warnings B's connector reports to B and nobody else. They never block serving, and they never go into anything A sees (task metadata, Agent Cards, grants, envelopes). The code is followed by its parameters in braces.

| Code | Params | Where | Meaning |
| --- | --- | --- | --- |
| `subscription_login_warning` | `provider` | B's connector log once the runtime is ready (`batonly-connector: warning: subscription_login_warning {provider=openai_codex}: ...`), `batonly connector doctor` (`WARN  Model login`, with the fix "use an API key for the shared agent's model, or accept that shared tasks use your personal subscription"; `--json` has `"code"` and `"params"`), and when B turns on starter tasks | A model login the shared agent's turns can use (its primary model or a fallback, any credential the runtime can rotate to) is B's personal subscription, whose terms may not allow serving other people (#525). "Sharer pays" (Mode 1) and starter tasks are still allowed. Never set in Mode 2, where the model is the loopback proxy. The Claude Code refusal (#52) is separate |
| `starter_key_failed` | `status` (401, 402 or 403) | B's connector log, `batonly starter status`, the control API's status and warnings, B's app | B's starter key failed: a 401, a 402, or a 403 naming the key limit or a budget, on a starter task's call ([starter-tasks.md § 4.4](starter-tasks.md#44-the-session)). New starter tasks are refused `starter_unavailable` until B fixes the key; shown until cleared. Any other 403 does not set it. The connector's log (`starter_key_failed <status>`) and the grant's audit log carry it too. `starter.resume` clears it |
| `starter_over_budget` | `per_person_usd`, `daily_budget_usd` | `grant.preview`'s `warnings` (the issue says it in words, for the CLI) | One person's starter tasks on the grant could cost more than B's daily starter budget; the daily budget is the limit |
| `subscription_login_not_checked` | — | `grant.preview`'s `warnings` | An agent newly gets starter tasks, and whether they would run on a personal subscription login could not be checked (the reasons are in `connector doctor` and B's log) |
| `loaded_skill_never` | `agent_id`, `skills` | `grant.preview`'s `warnings` (B's log, in words, when the grant is issued) | The grant marks `never` a skill the runtime loads for Modes 1 and 2 on that agent, so every Mode 1 and 2 task of this requester for it is refused `skill_denied` (#427) |
| `loaded_skill_ask` | `agent_id`, `skills` | Same as `loaded_skill_never` | The grant marks `ask` a skill the runtime loads for Modes 1 and 2 on that agent, so each Mode 1 and 2 task of this requester for it waits for B (#427) |
| `starter_budget_reached` | `day`, `spent_usd` | Same as `starter_key_failed` | Today's starter spend and reservations have reached the daily starter budget ([starter-tasks.md § 7](starter-tasks.md#7-abuse-and-bs-exposure)); new starter tasks are refused `starter_unavailable` until B's next local day or a higher budget; shown until cleared |
| `friends_route_unset` | none | The control API's status and warnings, B's app (C16 part 4) | B's connector serves friends' cards on the owner's OpenRouter key and no route is set ([Friends' cards on the owner's key](#friends-cards-on-the-owners-key-b-only-c16)), so no friend's card starts. Shown until a route is set: by the hourly refresh, or by "Check again" (`friends.check`) |
| `friends_key_failed` | `cause` (`revoked`, `limit`, `no_credit` or `unnamed`), `status` (the HTTP status) | Same as `friends_route_unset` | OpenRouter refused the owner's key on a friend's card. `revoked`: a 401; `limit`: the key's own limit (a 403 or 402 naming it); `no_credit`: a 402 naming the account's credits; `unnamed`: any other refusal of the key (a 402 naming no cause or one not listed here, or a 403 naming a workspace budget). A 402 naming the in-flight budget (`openrouter_in_flight_budget`) sets nothing. Set again at every refusal on any friend's card; shown until OpenRouter next answers a model call on the owner's key for any friend's card, or a key save (the connector starts again) |

`provider` values (stable `snake_case`; a receiver that doesn't know one shows it as a generic subscription login):

| Value | Login |
| --- | --- |
| `openai_codex` | ChatGPT / OpenAI Codex OAuth (OpenClaw `openai` or legacy `openai-codex` with an `oauth` profile; Hermes `openai-codex`) |
| `anthropic_claude` | A Claude Pro or Max login: OpenClaw `anthropic` with an `oauth` or `token` (setup-token) profile or `ANTHROPIC_OAUTH_TOKEN`, or the `claude-cli` runtime on Claude Code's own login; Hermes `anthropic` with a live OAuth credential, or with no `ANTHROPIC_API_KEY` |
| `nous_portal` | Nous Portal, signed in (Hermes `nous`; the anonymous tier is not a subscription) |
| `github_copilot` | GitHub Copilot (OpenClaw `github-copilot`, any credential including `COPILOT_GITHUB_TOKEN`; Hermes `copilot`) |
| `google_gemini` | A Google Gemini or Antigravity OAuth login (OpenClaw `google-gemini-cli`, `google-antigravity`; Hermes `solstice`) |
| `qwen_portal` | Qwen OAuth (OpenClaw `qwen-portal`, Hermes `qwen-oauth`) |
| `minimax_portal` | MiniMax OAuth (OpenClaw `minimax-portal`, Hermes `minimax-oauth`) |
| `xai_grok` | xAI Grok OAuth, SuperGrok or Premium+ (OpenClaw `xai` with an `oauth` profile, Hermes `xai-oauth`) |
| `other_oauth` | An OAuth login for another provider, such as OpenClaw's Chutes OAuth or `CHUTES_OAUTH_TOKEN` (a sign-in to B's Chutes account, not a named personal plan). OpenRouter's OAuth is not one: it mints a plain key |

## Starter tooling codes (B only)

Codes of B's starter-task tooling ([starter-tasks.md § 9](starter-tasks.md#9-control-api-387-and-cli)). They are for B's tools and nobody else: a refused `grant.issue` or `starter.*` command answers `{"ok": false, "error": <words for B>, "reason": <code>, "params": {}}`, and `batonly` prints the code in brackets after the words (`error: ... [starter_key_missing]`). A refused request changes nothing.

| Code | Where | When |
| --- | --- | --- |
| `starter_needs_a_paid` | `grant.issue`, `pair show`, `grant issue` | `starter` asked for an agent whose modes include 1 or lack 2 (`[1]`, `[1, 2]`, `[1, 3]`, `[3]`). Starter tasks are for an agent the other person pays for and B does not also host. A `starter` kept from the revision a re-issue starts from is **dropped** instead, with no error, when the re-issue makes the agent unfit ([starter-tasks.md § 4.5](starter-tasks.md#45-waits-approvals-and-instances)) |
| `starter_out_of_range` | same | `tasks` over 100, `spend_usd` zero or not a dollar amount (checked even with `tasks` 0), or one free task's cap above today's daily budget (it would never run). `tasks` 0 is "none", not an error. A person's total above the daily budget is a warning in the reply, not a refusal |
| `starter_key_missing` | same | No starter key is **bound** to the running connector's proxy (`[starter]` with its key file or variable usable, on `[mode2]`). Tested against the key the running connector holds, not against what `connector.toml` says, so a grant cannot carry `starter` before a restart binds the key. Only an ask is refused: a `starter` kept by a re-issue needs no key |
| `starter_not_kept` | `grant.issue` | A `kept_starter` entry that is not what the live revision has for that agent: on a new grant, on an agent that had none, or with other numbers. The connector decides what "kept" means; a client cannot add free tasks or numbers through it |
| `lapsed` | any command that must not run late: `starter.resume`, `starter.set_budget`, `starter.reset`, `starter.reset_day` (also unpair, erase, own-device marking) | The command waited more than a minute in the queue, or is dated in the future; nothing was changed. Run it again |
| `starter_audit_failed` | `starter.reset`, `starter.set_budget` (upward), `starter.resume`, `starter.reset_day` | The reset's intent entry could not be written (to the person's grant log, or to the connector audit file for a person with no grant), the person's grant could not be read, or a raise, a resume or a day reset could not be written to the connector audit file; nothing was changed |
| `starter_unknown_requester` | `starter.reset` | The `requester_id` or `peer` is not a person this connector has a record of (no task of theirs was ever admitted) |
| `starter_unknown_agent` | `starter.reset` | `agent_id` is not one of this connector's agents and has no count for that person |
| `starter_bad_budget` | `starter.set_budget` | `daily_budget_usd` missing, not a dollar amount as a string, or over 1000 |
| `starter_store_error` | `starter.*` | The connector's store could not be read or written; nothing was changed |

## Connector doctor codes (B only)

Codes `batonly connector doctor --json` gives a check (`"code"` and `"params"`), besides the warnings above. They are for B's tools and nobody else.

| Code | Params | Where | Meaning |
| --- | --- | --- | --- |
| `runtime_release` | `runtime`, `version`, `status`, `reason?` | The `Hermes release` and `OpenClaw release` checks | Whether the runtime's release is one Batonly reviewed the lockdown against (OC-03). `runtime` is `hermes` or `openclaw`. `version` is the runtime's version text (OpenClaw: the first release not reviewed, else the CLI's; Hermes: `hermes --version`'s first line) with every run of characters outside `[A-Za-z0-9._+-]` made one `-`, at most 64 characters, or `unknown` when nothing can be read (OpenClaw: when the CLI's or the gateway's version can't be read, which is then the reason given). `status` is `reviewed` (`PASS`), `unreviewed_allowed` (`WARN`: served only because `allow_unreviewed_runtime_version = true`) or `unreviewed_refused` (`FAIL`: not reviewed, or not readable, or an OpenClaw 2026.11.13 or later, which the opt-in does not cover; the check's text starts with `openclaw_version_refused`, `openclaw_version_unreviewed`, `openclaw_version_unknown` or `hermes_version_*`, followed by Dee's words with the version found and the version that works (for Hermes, the reviewed commit `b5f15a6d3188`), A0b #68). `reason` is `program_trust` on a Hermes the trust check refused: that refusal is not a version problem, its text starts `hermes_program_*` and it does not carry the A0b version words |
| `box_setup_complete` | none | The `Box setup` check (`PASS`) | The boxed runtime's one-time setup record is complete and its program is present; the box isolates the agent, so this line makes no claim that Batonly reviewed the agent's version |
| `peer_key_unusable` | `peer` | The `Paired device` check (`WARN`) | B holds a pin of the paired device `peer` whose encryption key can't be used, so nothing can be sent to it and no task from it is accepted; one check per such device. The same code as in [B command results](#b-command-results-and-errors-b-only) |
| `per_requester_copies_remain` | none | The `Copies` check (`FAIL`) | No agent has `isolation = "per_requester"`, but the store still holds copies of earlier requesters, so `connector run` does not start; the same code as in [B command results](#b-command-results-and-errors-b-only) |
| `old_id_not_purged` | none | The `Device key change` check (`WARN`) | The wipe of B's old ID on the relay failed 3 times and the key change promoted anyway; the same code as in [B key rotation codes](#b-key-rotation-codes-b-only-279) |
| `model_key_file_outside_data_folder` | none | The `Hermes model` and `OpenClaw model` checks (`WARN`, Windows only) | `[runtime.model] api_key_file` is usable but is outside Batonly's data folder (or climbs out of it with `..`), where Windows does not check who can read it (CN-15); move it into the data folder |
| `model_key_not_set` | none | The `Hermes model` check (`WARN`) | `[runtime.model]` reads the model's key from a variable that is not set in this shell, so `connector run` here would stop; the service never has it (unless installed with `--env`), so the app's setup check counts this line as a failure and offers the key screen (G24) |
| `model_key_file_unusable` | none | The `Hermes model` and `OpenClaw model` checks (`FAIL`) | `[runtime.model] api_key_file` cannot be used: missing, not a plain file of the user's, readable by others, or not one token of visible text. The code carries nothing of the file |
| `openclaw_program` | `problem` | The `OpenClaw program` check (`FAIL` or `WARN`, macOS; #1351) | The OpenClaw program `connector.toml` names (`openclaw_bin`, else `openclaw` on the connector's `PATH`) and the Node.js it runs on (`node_bin`, else the first `node` on that `PATH`), as the trust check judges a setup that runs before every start. `problem`: `program_missing` or `node_missing` (`FAIL`: a named path is gone; no other one is started), `anyone_can_change` or `other_account` (`FAIL`: refused at every start), `group_can_change`, `cannot_tell` or `check_unfinished` (`WARN` until 0.10.0, then `FAIL`). Never a path |
| `openclaw_gateway_not_answering` | `copies_retry?` | The `OpenClaw gateway` and `OpenClaw gateway (CLI)` checks (`FAIL`; #1496) | The OpenClaw gateway did not answer over HTTP (`gateway_url`), or through `openclaw gateway call status`, within the check's wait: it may still be starting, or it is not running. `copies_retry: "true"` (C99, #1817): the running connector's copies' start waits for OpenClaw and is tried again every 2 minutes (`daemon/copies_start`, fresh), so a friend's card waits in the connector; the line then also says that Batonly tries again, and the `Copies runtime` line stands down to "Waiting for OpenClaw." (`SKIP`, no fix) instead of failing `copies_not_taken_in` beside it. Absent otherwise: no word of waiting or retrying. Only a gateway that gives no answer gets it: not one on another port than OpenClaw's own config gives, nor a `status` call that answered with an error (such as gateway auth), which fail without a code at once. `connector doctor` asks once; the app's setup check waits up to 25 s for it, asking every 2 s, and only the last answer is reported |
| `openclaw_settings_refused` | `plugins`, `others`, `removable`, `codex_installed` | The `OpenClaw gateway settings` check (`FAIL`; #1495) | B's OpenClaw config has settings that apply to every agent on the gateway, the shared one included, which the lockdown refuses and the connector's write leaves as they are, so the connector refuses to share before it changes anything in the config (the same rule the connector runs before its first write). `plugins`: the IDs of the refused `plugins.entries.<id>` settings, comma-separated, each only letters, digits and `-` (empty when none); `others`: how many other settings are refused (such as `wizard` or `tools.profile`); `removable` (#1516): the refused settings the app may offer to remove after the owner's yes, comma-separated, from `lockdown::OPENCLAW_REMOVABLE_SETTINGS`: `plugins.entries.codex` (only when exactly onboard's `{"config": {"sessionCatalog": {"enabled": false}}}` and Codex is not installed), `skills.install` (only when exactly `{"nodeManager": "npm"}`) and `tools.profile` (only when exactly `"full"`), when nothing else is refused; empty otherwise. `codex_installed`: `true` when the Codex entry is refused and the Codex program is installed (no button then: Codex runs without its entry), else `false`; installed is a `plugins.list` record `codex` with an origin other than `bundled`, on or off, except OpenClaw's own not-installed catalog record (exactly `installed: false` and `state: "not-installed"`), and always when the readiness check finds Codex running ([openclaw-defaults.md](../dev/openclaw-defaults.md#openclaws-own-setup-settings-1516)); an unreadable list gives `false` with `removable` empty. The check's text names each setting and why; when `removable` is not empty it names the settings only, and the fix names `batonly connector remove-openclaw-settings` |
| `openclaw_shared_agent_refused` | `part` | The `Lockdown` check (`FAIL`; C105, #1851) | The lockdown refuses the shared OpenClaw agent as `openclaw.json` and the shared folder hold it (the check runs once the agent's entry is there). With no connector running on the data folder, what every start writes or makes on the shared agent before its own verify is judged as the start leaves it: the shared agent's entry and its bindings, the three switches (memory-core's dreaming, the `deep-research` entry, the `session-memory` hook), the lookup tool's names in the owner's own agents' deny lists, memory dreaming's files in the shared folder and the folder itself (only with no link anywhere on its path). Everything else is judged as it is, except one named exclusion: the settings the `OpenClaw gateway settings` check refuses (exactly the names it lists, `openclaw_settings_refused`, which keeps failing on them with its remover) are left to that check, so the box gives one next step for them. While a connector runs, all of it is judged as it is. `part`: for a refusal of the settings, the first that is true of `folder` (an owner's agent's workspace overlaps the shared one), `lookup` (with the agent's lookups on, the owner's own agents do not deny the lookup tool), `entry` (the shared agent's own entry or bindings), `switch` (one of the three switches is not off), `gateway` (anything else outside the shared agent); for a refusal on disk, which is judged after the settings pass, the first of `folder`, `folder_link` (a link on the shared folder's path), `folder_spelling` (the shared folder written in another spelling), `dreaming_files`, `folder_missing`. With no connector running only `folder`, `folder_link` and `gateway` are given: what `lookup`, `entry`, `switch`, `folder_spelling`, `dreaming_files` and `folder_missing` name is judged as the start leaves it, and what is still refused there is outside the shared agent (such as `agents.ownership` not `"explicit"` while the lookup tool is in `mcp`, which the start writes but the doctor judges as it is), so it is given as `gateway`. The app's line names no setting, agent, path or file; the check's text names each |
| `copies_need_openrouter` | none | The `Connector config` check (`FAIL`) | A config with friends' copies (`isolation = "per_requester"`, no `[mode2]`) whose `[runtime.model]` key is not an OpenRouter key: friends' cards on the owner's key run only on the key box's routing (Batonly's models, endpoints set to keep nothing), so the connector refuses to start (Sam, 16 Dec). This includes a model on the owner's own computer (`provider = "custom"`). The line carries Dee's words, and its fix names the full path of `connector.toml` and how to set an OpenRouter key by hand; it never asks for the key itself in the file or on a command line |
| `windows_copies_refused` | none | The `Connector config` check (`FAIL`; item 1039) | `connector.toml` asks for a copy of the agent for each friend (`isolation = "per_requester"`) on Windows, which does not serve copies yet (#668), so the connector does not start. The line is Dee's, the same words as the load error without the `[agent <id>]` the load adds for the log; its fix says to take that line out of the file |
| `shared_openclaw_model` | none | The `Connector config` check (`FAIL`; item 1039) | `[runtime.model]` on a shared OpenClaw agent (no `isolation = "per_requester"`), on any system: a shared OpenClaw agent always uses the owner's own OpenClaw model, so the connector does not start. Dee's words; the fix says to take `[runtime.model]` out of the file |
| `openclaw_no_account` | none | The `OpenClaw account` check (`WARN`, Windows only; item 1039) | On Windows Batonly can't give a friend a model of its own, so OpenClaw must have an AI account of the owner's. Reported only when it is certain that OpenClaw has none: the primary model is on a hosted provider that needs an account (not a local model, a cloud login, the Mode 2 proxy or a runtime with a login of its own), with no auth profile in `openclaw.json` or in any store the agent reads, no `models.providers` entry for it, no variable at all in OpenClaw's `.env` files or `env`, and none that OpenClaw reads for that provider in the connector's own environment; a personal subscription, an API key, and anything not known give no line here. It is a warning, never a failure, and stays out of the app's setup check `ok` (it never stops Continue or turning sharing on): files can't rule out a token only in the gateway's own process environment, and any limit of the detection (the providers that read one: Anthropic, GitHub Copilot, MiniMax, Chutes) gives no line. The words are Dee's: "Batonly can't find an AI account in your OpenClaw settings. If your friend's cards don't get done, OpenClaw may need one: on Windows, Batonly can't give your friend a model of its own." Read-only, no key is read (`openclaw_has_no_account`). The gateway's own process environment is not seen |
| `copies_not_taken_in` | none | The `Copies runtime` check (`FAIL`; item 963, #1797) | B's per-requester copies of an OpenClaw agent are not taken in (the running connector's copies runtime reports `serving: false`) while OpenClaw's gateway has not named its version to the connector (`openclaw_ready: false`): sharing started before OpenClaw was ready. While the connector's start is still failing it answers no command, and the doctor reads the start's own fresh record instead (`daemon/copies_start` in the wire store, written after each failed try with `openclaw_ready: false`). The connector's start tries the copies again every 5 s for the first minute and then every 2 minutes (`daemon::COPIES_START_EVERY`), judging B's global `tools.profile` with the versions it asks for then, so they are taken in once OpenClaw answers. Not serving after OpenClaw answered is another cause, a warning as before |
| `openclaw_foreign_peers` | none | The `OpenClaw config` check (`FAIL`; C104, #1847) | OpenClaw's config has `channels.a2a` peers Batonly did not create (left from an earlier setup, or the owner's own), so the connector shares nothing until they are removed or another OpenClaw instance is shared. The app's line names no peer |
| `connector_runtime_missing` | none | The `Connector config` check (`FAIL`; C104, #1847) | `connector.toml` has no `[runtime]` section (the loader's `missing field \`runtime\``), so no runtime check can run |
| `openclaw_gateway_auth_mode` | none | The `Lockdown` check (`FAIL`) and, when only auth settings are refused, the `OpenClaw gateway settings` check (`FAIL`); C104, #1847 | OpenClaw's `gateway.auth.mode` is set and is not `"token"`, so the connector shares nothing. Named before `openclaw_auth_profiles` when both are there. The app's line names no setting or value |
| `openclaw_auth_profiles` | none | The `Lockdown` check (`FAIL`) and, when only auth settings are refused, the `OpenClaw gateway settings` check (`FAIL`); C104, #1847 | OpenClaw's root `auth` block (its AI account logins) is one the lockdown refuses (`openclaw_auth_profiles`: an unreviewed key or shape, or a login that names a provider of Batonly's). The app's line names no setting or value |
| `service_holds_model_key` | none | The `Service file` check (`WARN`) | The installed service file (LaunchAgent or user unit) of this data folder still sets a model key variable, so it holds the key in clear although `[runtime.model]` reads it from `api_key_file`; start, restart and enable refuse it (`service_unit_unsafe`, `model_key_in_unit`) until `service install` writes it again without `--env` |

## Service codes (B only)

Codes of the connector's per-user service operations (`batonly-connector` `service`, #387), behind `batonly connector service` and, later, B's app. A failure carries a code and `params`; the English beside it is what the CLI prints and is never parsed. They are not command results, so they are not in [B command results and errors](#b-command-results-and-errors-b-only), and they are never sent to A. `params` never holds a variable's value.

| Code | Params | Meaning |
| --- | --- | --- |
| `service_unsupported_os` | `os` | No service support on this operating system (macOS, Linux and Windows have one), or a verb Linux does not have (`disable`, `enable`: switching the service off across logins) |
| `service_unit_foreign` | `path` | The unit file was not written by batonly; it is neither replaced, removed, started nor stopped |
| `service_unit_other_data_dir` | `path`, `data_dir` | The unit serves another data directory: uninstall that first, or start, stop or restart it with that data directory |
| `service_bad_path` | `path` | A path a unit file cannot hold: not absolute, not UTF-8, a control character, or no folder |
| `service_bad_env` | `name`, `problem` | `problem` is `bad_name`, `control_character`, `not_set`, `set_by_service`, `model_key_needed` or `starter_key_needed` |
| `service_manager_failed` | `tool`, `status` | `tool` is `launchctl`, `systemctl` or `id` (`id`: the user ID could not be read; no program is run for it). `status` is `failed`, `not_runnable` (the tool could not be run), `still_stopping` (the service had not stopped after 65 s: from stop on macOS and Linux; from uninstall and restart on macOS only, since systemd runs those to the end itself) or `no_user_id` |
| `service_not_set_up` | `path` | There is no `connector.toml` |
| `service_config_invalid` | `path` | `connector.toml` does not load |
| `service_runtime_refused` | none | The configured runtime is the test stand-in and was not allowed for the service |
| `service_root_refused` | none | Run as root; the service is per user. Every service operation checks this first, before it reads, writes or runs anything |
| `service_io` | `path` | A file or folder could not be read, written or removed |
| `service_not_installed` | `path` | There is no unit file to start, stop or restart; install the service first |
| `service_unit_changed` | `path` | The unit carries batonly's marker but is not exactly what `install` writes (edited since); start and restart refuse it; run `install` again |
| `service_unit_unsafe` | `path`, `problem` | Install, start, restart and enable do not load it. `problem` is `link` (the unit file is a link), `not_file`, `owner` (owned by another user), `writable` (group or others may write it), `folder_link`, `folder_owner` or `folder_writable` (the same for the unit's folder; `path` is the folder), `program_owner` or `program_writable` (the program the unit runs, which must be yours or root's; `path` is the program), `drop_in` (`path` is the systemd `<unit>.d` folder with files in it, or a drop-in systemd reports) or `fragment` (systemd loads the unit from another file) or `model_key_in_unit` (the unit still sets the model key's variable, the key in clear, although `[runtime.model] api_key_file` is set now; `install` again without `--env` for it; Phase 2B G3b) |
| `service_busy` | `path` | Another process (the app or a terminal) holds the service lock for this data directory (`path`, `connector/service.lock`) and did not let go within 10 s |

## B key rotation codes (B only, #279)

**Built in #279 PR 3 to 4a, except `identity_unreadable` (decided, not built); `old_id_not_purged` is built in PR 4b (#1088).** Codes of B's own device-key rotation ([provider-key-rotation.md](provider-key-rotation.md)) that only B's tools see. The two task reasons A sees, `provider_rotating` and `provider_key_rotated`, are under [Task reasons](#task-reasons). `rotation_under_way` and `revoke_reason_reserved` are refusals of B's own `grant` commands (the connector sends each in the command's result as `code`), so they are also in the [B command results](#b-command-results-and-errors-b-only) table, with A's `B_COMMAND_CODES` list; a test fails if that table names a code the list does not. The params of each code are TBD; the `connector doctor --json` shape of `old_id_not_purged` is in [Connector doctor codes](#connector-doctor-codes-b-only) once PR 4b merges.

| Code | Kind | Where | Meaning |
| --- | --- | --- | --- |
| `rotation_under_way` | Command refusal | `grant issue` and any change of a grant (`grant.issue`), from step 3a (serving stopped) until step 8 reopens serving, and for a peer whose grant is still waiting to be re-issued | B's connector is rotating its device key, so no grant is issued or changed. `grant revoke` is never refused for this ([provider-key-rotation.md § Grant commands during a rotation](provider-key-rotation.md#grant-commands-during-a-rotation)) |
| `identity_unreadable` | CLI failure (decided, not built: today `batonly identity rotate` answers the generic `error` with the load's text) | `batonly identity rotate` on B | B's device identity cannot be read. The CLI reaches this through a load that never creates an identity, so nothing is created. Nothing can sign the rotation without the old key, so the answer points to the re-pair steps: start the connector on a fresh data directory and pair again with each requester ([provider-key-rotation.md § Lost old key](provider-key-rotation.md#32-lost-old-key)) |
| `rotation_sent` | Daemon refusal | `identity discard` (#279 PR 3) | The key change was already sent to a paired device (a notice is queued, or the key store says "sent"): it only goes forward. Provisional, like the other `rotation_*` refusals of the daemon, until PR 4 agrees them |
| `rotation_tasks_open` | Daemon refusal | step 6a (#279 PR 3) | A task is still open under a grant that 6a must revoke (serving was stopped, so it is ended first); 6a is tried again. Provisional |
| `rotation_peer_unavailable` | Daemon refusal | step 8 re-issue (#279 PR 3) | The peer's grant waits to be re-issued: it is not paired (loaded) now. Provisional |
| `revoke_reason_reserved` | Command refusal | `grant revoke --reason ...` (#279 PR 3) | The reason is one the connector keeps for itself (`peer_unpaired`, `peer_key_rotated`, `provider_key_rotated`; compared without case and surrounding blanks): its tasks would end with a code A reads as the connector's own doing. Give another reason or none |
| `rotation_finished` | Daemon refusal | `identity discard` (#279 PR 3) | The key store already holds the new key; there is nothing to discard. Provisional, as above |
| `old_id_not_purged` | Status | `connector doctor`, `batonly identity rotation`, the rotation's device-level record | The wipe of the old ID on the relay (step 6d) failed 3 times and the rotation promoted anyway. It stays for good. Its text says: "the old ID was not wiped on the relay: it keeps its place on every requester's allowlist, so whoever holds the old key can still send to a requester that has not applied the change; ask each such requester's user to remove the pair". There is no retry after promotion |

## Config backup codes (B only, #393)

Codes of `batonly connector config list|diff|undo` and of the backup the connector takes before each write to B's `openclaw.json` (`config_backup`). With `--json` the CLI prints `{"error": <code>, "message": ...}`; the English is never parsed. Never sent to A. A failed backup stops the write: the connector's config write then fails as `not writing OpenClaw's config: its backup failed (...)`.

| Code | Meaning |
|---|---|
| `config_backup_io` | A backup, its record or the config file could not be read or written |
| `config_backup_bad_record` | A backup record that does not parse or names another backup; the connector sets it aside (`<id>.meta.bad`); its copy is kept |
| `config_backup_unknown` | No backup with that ID (`batonly connector config list` shows them); exit 2 |
| `config_undo_connector_running` | Undo refused: the connector is running on this data folder and would write the config again when it starts; stop it first |
| `config_undo_changed_since` | Undo refused: the file changed since Batonly last wrote it; `--force` puts the backup back anyway, after backing up the current file |
| `config_unreadable` | The backup or the file is not JSON or JSON5 that can be read, so no diff |

## Config read codes (B only)

Codes of the control socket's config ops: the reads `config.get` and `config.diff` (#387 PR H1) and the writes `config.update` and `config.undo` (#387 PR H2) ([ui-contract.md § 5.5](../dev/ui-contract.md), *Config*; `daemon/config_ops.rs`, `daemon/config_ops/write.rs`). For the reads they are refusals of a read: nothing is queued, written or backed up. The writes are command results, so every code here is also in [B command results](#b-command-results-and-errors-b-only) and A's `B_COMMAND_CODES`; the writes also send `preview_changed`, `bad_request`, `not_confirmed`, `lapsed` and `store_error` (that table). Never sent to A. A file that can't be read is `store_error`. No refusal repeats a value of the file or of the patch; a member name shaped like a key is named `<hidden>`.

| Code | Params | Meaning |
| --- | --- | --- |
| `config_invalid` | `problem`; `key` (dotted, or `(patch)` for the whole patch) except for the file itself | `config.get` and `config.diff`: `connector.toml` is missing (`missing`) or does not load as the connector loads it (`file_rejected`; `batonly connector doctor` says why). `config.diff` only: the patch names a key the file has no place for (`unknown_key`; a dotted member name is one), gives a value of the wrong kind (`wrong_type`), would make the file one the connector refuses (`rejected`; the connector's words are in `error`), or is over its bounds (`too_large`: 16 KiB of JSON; `too_many_keys`: 64 members; `too_deep`: 4 tables). `config.update` and `config.undo`: the same, and `not_editable` when the file is laid out so that an in-place edit would not give exactly the change (change it by hand). `sharing.lookups_on` and `sharing.lookups_off` (C27) send `file_rejected`, `not_editable`, `link_not_private`, `other_config_file` (no `key`), and `lookups_on` also `lookup_path` (no `key`): the lookup tool could not be put in the agent program's settings (the connector not running as `batonly` or `batonly-connector`, a `$` in a path, or for Hermes a path outside printable ASCII); nothing is written. All four ops: `other_config_file` (no `key`): the connector was started with `--config` naming a file other than the data folder's `connector/connector.toml`. The writes: `link_not_private` (no `key`): `connector.toml` is a link into a folder that is not this user's alone (on Windows, any link). `config.undo`: `newer_change`: a later backup changed this key. The desktop app, before its dialog: `not_shown_whole`: a new value it cannot show whole (over 120 characters, or with characters or spacing a dialog line drops) |
| `config_key_refused` | `key` | `config.diff`, `config.update`, `config.undo`: the app may not change this key: `relay`; the runtime's kind, programs, paths and endpoints; `allow_unreviewed_runtime_version` and `allow_hermes_install_env` (their own dialog); a key that holds or names a secret (a key's file or variable); in H1 also the agents, `blob_origins`, the ports and the Mode 2 and model endpoints |
| `config_secret_refused` | `key` | `config.diff`, `config.update`, `config.undo`: the value is shaped like a secret (a model-key prefix, user information or a secret-named parameter in a URL, an authorization value, a `name=value` with a secret name, or a long run of letters and digits as a token has, names shaped like model ids, made of short words, dates and sizes joined by `-` or `_`, excepted); secrets never go into `connector.toml` through the app. `config.update` and `config.undo` also refuse a change whose current value in the file is shaped like one (a backup would hold it): change it by hand |
| `config_write_failed` | `path` (`connector/connector.toml` or `connector/config-backups`, relative to the data folder) | `config.update`, `config.undo`, `sharing.lookups_on`, `sharing.lookups_off` (`path` the file only): the file or its backup could not be written, so nothing was changed (a backup made for a write that then failed is taken out again); the connector's log says why |

## Connector setup codes (B only)

Codes of setting up `connector.toml`, which `batonly connector init` and the desktop app's setup share (`init_connector`, `daemon/setup.rs`; #1170). `batonly` prints the words, not the code. Never sent to A.

| Code | Params | Meaning |
| --- | --- | --- |
| `init_config_exists` | none | `connector init` and the app's setup: a `connector.toml` is there already; it is never overwritten (edit it instead) |
| `init_fake_refused` | none | Setup for the fake runtime in a release build: the test stand-in is left out of it, so no config that could never run is written |
| `init_openclaw_only` | none | OpenClaw's config path, state folder or gateway URL given for a runtime that is not OpenClaw |
| `init_bad_gateway_url` | none | The gateway URL is not `http://127.0.0.1:<port>` or `http://[::1]:<port>` |
| `init_openclaw_lookup` | none | OpenClaw's config could not be looked up (a path that cannot be used) |
| `init_bad_agent` | none | The shared agent's name does not make a config that loads |
| `init_hermes_bin_refused` | none | A Hermes program was given for another runtime, or as a path that can't be a setting (not absolute, not plain text) (#1342) |
| `init_openclaw_bin_refused` | none | An OpenClaw program or the Node.js it runs on was given for another runtime, a Node.js without the OpenClaw program, or a path that can't be a setting (not absolute, not plain text) (#1351) |
| `init_folder_failed` | none | The data or connector folder could not be made, or made owner-only |
| `init_write_failed` | none | `connector.toml` could not be created or written; no config was written |

## Model key file codes (B only)

Why `[runtime.model] api_key_file` (Hermes, Mode 1) cannot be used (Phase 2B G3). Printed by `connector run` and `connector doctor` as `[runtime.model] api_key_file <path>: <text> (<code>)`, never with anything the file holds. The codes are `starter_key::Problem::code`'s.

| Code | Params | Meaning |
| --- | --- | --- |
| `missing` | none | There is no such file |
| `symlink` | none | It is a symbolic link; put the key in the file itself |
| `not_regular_file` | none | A folder or a device (on Windows also a file that changed between the two opens) |
| `wrong_owner` | none | The file belongs to another user (Unix) |
| `loose_permissions` | none | Other users can read it (Unix); `chmod 600` |
| `hard_linked` | none | The file has a second name (Unix) |
| `too_large` | none | More than 4096 bytes |
| `empty` | none | Nothing in it |
| `bad_format` | none | More than one token, non-visible or non-ASCII characters, or over 512 characters |
| `unreadable` | none | It could not be read (a permission error, say) |

## OpenClaw reserved agent IDs (B only, C51)

The connector refuses to start (and `connector doctor` reports) an OpenClaw setup in which an agent of the owner's own has an ID Batonly keeps for itself ([connector.md](../dev/connector.md), [openclaw-defaults.md](../dev/openclaw-defaults.md)). The refusal is in the connector's log as `agent_id_reserved (agent=<id>, prefix=<prefix>): ...` (`lockdown.rs`), or, for the `rh-req-*` copies, `agent_id_reserved (<place>): ...` (`runtime/openclaw/instances.rs`). The app reads the log line (`connector_start_error`) and passes the code, and `agent` only when it is a clean reserved ID in the connector's own form (`rh-...` or `mode3`, lowercase letters, digits, `_` and `-`, at most 64): never any other text from the log.

| Code | Params | Meaning |
| --- | --- | --- |
| `agent_id_reserved` | `agent`? | An agent of the owner's own has an ID Batonly reserves (`prefix` is `rh-` or `mode3`): the owner renames it in OpenClaw |

## Connector status codes (B only)

Codes in the `status.get` answer of B's control socket and in its `health.changed` event ([ui-contract.md § 5.4, § 5.5](../dev/ui-contract.md), #387 PR F2; `daemon/status.rs`). They describe B's own connector to B's app and are never sent to A. They stand in for text the connector never passes on: a relay's error message, a runtime's reason.

| Code | Member | Meaning |
| --- | --- | --- |
| `no_answer` | `relay.cause` | The connect to the relay timed out |
| `network` | `relay.cause` | The connection failed or was closed (no route, refused, TLS, a close, a frame the client does not understand). A relay `err` is its own code instead (`relay.auth_failed`, `relay.clock_skew`, … from [Relay layer](#relay-layer)) |
| `relay_not_tls` | `relay.cause` | The relay URL is not `wss://` and its host is not this computer, so the connector does not dial it; looked at again every 60 s, until another pairing changes the URL |
| `sign_in_barred` | `relay.cause` | This device's key change closed the old ID's session for good, so the connector does not sign in as that ID (`relay.state` `retrying` with no `retry_at`) |
| `runtime_unavailable` | `runtimes[].code` | The runtime is not running or not reachable (the task reason of the same name is what a task that could not start gets) |
| `openclaw_gateway_not_answering` | `runtimes[].code` | OpenClaw's gateway did not answer (down, still starting or hung); it fixes itself when it answers. `runtimes[].copies` says whether the friends' copies are on: then a friend's card waits, where without them a card's start fails (C87) |
| `runtime_refused` | `runtimes[].code` | The lockdown refused the shared agent's runtime config or release, so sharing is paused: every task that starts fails `runtime_unavailable`. The running connector asks again at least once a minute (C61) and goes on once the cause is gone; `runtimes[].cause` says which |
| `runtime_setting_on` | `runtimes[].cause` | A switch the connector turns off in OpenClaw while it shares (memory dreaming, the `deep-research` plugin, the `session-memory` hook) was turned back on |
| `runtime_release_unreviewed` | `runtimes[].cause` | OpenClaw was updated to a release newer than the ones Batonly has reviewed (a newer Batonly may serve it); an older or unreadable release, or a Hermes one, is `runtime_config_changed` |
| `runtime_entry_changed` | `runtimes[].cause` | The shared agent's entry (or a Mode 3 slot's) in the runtime's config is not the one the connector wrote |
| `runtime_config_changed` | `runtimes[].cause` | Any other lockdown refusal of the runtime's config or release |

## Control socket codes (B only)

Codes B's connector sends on its control socket ([connector.md § Control socket](../dev/connector.md#control-socket), [ui-contract.md § 5.1, § 5.2](../dev/ui-contract.md)) about the connection itself, before or around a request (#387). A refusal is a line `{"id", "ok": false, "code", "params", "error", "reason"}`, the shape of [B command results](#b-command-results-and-errors-b-only); `id` is absent when the connection is refused before a request, or when the line held no valid `id`. The in-flight and per-minute limits count every connection together (the socket's), and each connection also has its own in-flight limit (4). They are not command results, so they are not in that table or in A's `B_COMMAND_CODES`, and they are never sent to A. An op the socket does not serve is `unknown_command` (`test.*` included); a second `hello` is `bad_request`, and so are `params` holding a member the op does not take or one of the wrong type (each op takes its queue body's members; `confirmed`, a boolean, only on the ops that need the yes; `status.get`, `approvals.list`, `peers.list`, `grants.list` and `config.get` take none; `config.diff` takes `patch`, an object, and is `bad_request` without it; `config.update` takes `patch` (an object) and `preview_id` (a string), `config.undo` takes `backup_id` (a string), each with `confirmed`; `activity.list` takes `recent_limit` (0 to 200) and `recent_hours` (0 to 720); `command.status` takes `command`, a row number of 1 or more, and is `bad_request` without it; `events.subscribe` takes `since`, an integer, and `boot`, a string), with `params.member` naming it (at most 64 bytes); a store that cannot be read or written is `store_error` (B command results).

| Code | Params | Meaning |
| --- | --- | --- |
| `peer_not_same_user` | none | The connecting process runs as another user (root included, unless the connector itself runs as root); the connection is closed |
| `hello_required` | none | The first request is not `hello`; the connection is closed |
| `api_version_unsupported` | `supported` | No API version both sides speak; `supported` lists the connector's. The connection is closed |
| `bad_frame` | none | A line is not one JSON object with `id` and `op` (and an object `params`), or has another top-level member; or `hello` has no list of 1 to 64 integer `versions`, or a `client` or `client_version` that is not a string of at most 64 bytes. The connection is closed |
| `request_too_large` | `limit_bytes` | A request line is over 262,144 bytes; the connection is closed |
| `duplicate_request_id` | none | The `id` is already open on this connection |
| `too_many_connections` | `limit` | The connector holds its limit of connections and none is idle to close in its place; the connection is closed |
| `too_many_requests` | `limit`, `retry_after_ms` | Over the socket's in-flight limit (16), the connection's (4) or the per-minute limit of changing ops (120); nothing was queued. The safety ops (`grant.revoke`, `task.stop`, `sharing.pause`, `peer.remove`) are exempt from those and have their own bound of 16 in flight together; over it the client sends the op through the file queue (a pause while the last one waits, or while sharing stays paused after it, is answered from that one unless a `sharing.` row was queued after it) |
| `connector_stopping` | none | The connector is stopping. An op already queued runs at its next start unless it lapses first; one not yet queued was not queued |
| `subscription_exists` | none | `events.subscribe` on a connection that already holds a subscription (one per connection); the connection and its subscription stay |
| `unknown_command_row` | `command` | `command.status` names a row number no queued command has (#387 PR G1); the connection stays |

The pointer file `connector/control.path` carries one of these when the connector runs without a socket:

| Code | Params | Meaning |
| --- | --- | --- |
| `control_path_unsafe` | `path`, `problem` (`link`, `not_owner`, `open_to_others`, `not_socket`, `not_folder`, `shared_temp`; on Windows `pipe_taken`) | The socket's folder, or what is at its path, fails the checks (`shared_temp`: the per-user folder variable names `/tmp` or `/private/tmp`, or a folder under it, or holds a `..`); it is left alone. On Windows (`pipe_taken`, `path` the pipe's name): a pipe of the connector's name exists already, made first by another process; it is refused, never joined (#387 PR E2c) |
| `control_path_unavailable` | none, or `problem` (`path_not_utf8`) | The default path is too long and there is no private per-user folder, or the socket (Windows: the pipe) could not be made; with `path_not_utf8`, the data dir's path is not UTF-8, so the pointer file could not name the socket as it is |

## Control socket client codes (B only)

Codes B's app finds itself when it reaches for the connector's control socket (#387 PR F3a, `apps/desktop/src-tauri/src/control_client.rs`; [ui-contract.md § 5.7 step 3, § 5.8](../dev/ui-contract.md)), as `{code, params}`, never sent by the connector and never sent to A. Besides these, the app passes on the pointer file's `control_path_unsafe` and `control_path_unavailable` (above), reports `control_path_unsafe` itself when its own folder check fails (`link`, `not_owner`, `open_to_others`, `not_folder`) or when the pointer file names a path other than the one the connector's rule gives (`problem`: `not_expected_path`; the client never connects there), and uses the existing `no_connector`, `connector_not_running` and `unknown_command` (`params.op`: the connector's `hello` does not list the feature the op needs, so nothing was sent).

| Code | Params | Meaning |
| --- | --- | --- |
| `server_not_same_user` | none | The process serving the socket runs as another user (its peer credentials, read right after connecting; on Windows the token user of the process that made the pipe instance, #387 PR E2c); nothing was sent |
| `control_socket_missing` | none | The connector runs and takes commands but wrote no pointer file: it is from before the control socket; restart it to finish the update |
| `starting` | none | The connector holds its lock but wrote no pointer file and does not take commands yet |
| `connect_failed` | none | The connection was refused, closed before `hello` answered (`too_many_connections` included), or closed before a call's answer; the app tries again after its backoff (1 s, doubling to 30 s) |
| `response_too_large` | `limit_bytes` | An answer line over 67,108,864 bytes; the connection is closed |

## Connector service client codes (B only)

Codes B's app finds itself when it works the connector's service from the window (#387 G3, `apps/desktop/src-tauri/src/connector_service.rs`; [ui-contract.md § 5.7, § 5.10](../dev/ui-contract.md)), as `{code, params}`, never sent by the connector and never sent to A. Besides these, the app passes on the service library's codes (§ Service codes above, with their params and without their English), the lookup's `data_dir_ambiguous`, and uses the existing `no_connector` (no connector is set up, or simulated peers) and the system dialog's codes (`not_confirmed`, `confirm_too_fast`, `dialog_open`, `confirm_wait`, `confirm_timed_out`).

| Code | Params | Meaning |
| --- | --- | --- |
| `service_call_timeout` | `waited_s` | The service manager did not finish within the app's wait (30 s for a read, 150 s for install, start and restart, 100 s for stop, 90 s for the details); the call goes on, and `connector-state-updated` says what came of it |
| `connector_program_not_found` | `looked_in` (the folders, in order) | Install: no `batonly` program in the app's `PATH` or the usual install folders (macOS and Linux: `/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin`, `~/.cargo/bin`; Windows: `~\.cargo\bin`); install it, or run `batonly connector service install` in a terminal |
| `service_calls_pending` | `limit` | All places of its pool are taken: the actions and the app's other reads have four places, the main window's polled reads two of their own (`limit` says which). A call that timed out keeps its place until the service manager's command ends or is stopped after 90 s; nothing was started, try again in a moment. Since #1842 the main window's polled reads (`connector_state`, and the start error's read) have two places of their own, so they never take the places a turn-on or other action needs, and `connector_state` runs one read at a time: one asked meanwhile waits for the running read, at most 45 s, and takes its answer or a newer one, never an older one (#1811; at app start #1890). If that read failed, one waiting read reads for the others; it reads itself only if none ended in time. Every read is numbered at its start, and an answer that ends after a newer one never replaces it. A polled read refused this way is a failed re-read: the screen keeps what it shows. The watch loop, `republish` after an action and the tray read over the four places, as before |
| `connector_app_location` | `kind` (`disk_image`, `downloads`, `translocated`; Windows: `downloads`, `network`, `temporary`) | "Keep sharing": the app runs from a place that goes away or is read-only (a disk image, the Downloads folder, a translocated copy; on Windows Downloads, a network share or the temporary folder), so the service it would install breaks at the next login; nothing was installed or asked. Move Batonly to Applications first (Windows: install it, for example under Program Files) |

## "Approve and stop asking" codes (B only, #407 part 2)

App-local codes of `connector_approve_and_allow` (`apps/desktop/src-tauri/src/control_client/ops.rs`; [ui-contract.md § 5.10](../dev/ui-contract.md)): the app decides them itself, as `{code, params}`, and the connector never sends them and they never go to A. They are decided after the app has read the waiting request (`approvals.list`) and the requester's grant (`grants.list`), and before it sends anything that changes (`grant.issue`, `task.approve`). The connector's own codes in the same flow, such as `revocation_in_progress`, `superseded` and `stale_revision`, are in the tables above.

| Code | Params | Meaning |
| --- | --- | --- |
| `not_a_skill_start` | `kind` | The waiting request is not a task start (an answer, or the runtime's own question), so no skill policy decides it |
| `no_skill` | none | The waiting task names no skill (plain chat) |
| `no_grant` | none | The requester has no live grant (none, or revoked) |
| `grant_unreadable` | none | The requester's grant is stored but can't be read |
| `skill_not_ask` | `policy` | The grant does not have the skill at `ask` on the task's agent; `policy` is what it has, `none` when the agent is not shared |
| `grant_agent_caps` | `agent_id` | An agent of the grant has its own caps, which a re-issue from the app cannot carry over (as `batonly grant issue`); change the grant with the CLI |
| `grant_modes_differ` | none | The grant's agents share no mode, or an agent's default mode is not the first of the shared ones, so one `spec` can't say what the grant has |

## Grant question code (B only, C48)

`nothing_to_change` (no params): the app's own code for `connector_grant_issue` when a fresh `grant.preview` shows that an existing grant would not change at all. Nothing is asked and nothing is sent.

## Web search codes (B only, C63)

Refusals of the connector's `websearch.key.set` and `websearch.key.remove` (`crates/batonly-connector/src/daemon/web_search.rs`, `code`; [ui-contract.md § 5.5, *Web search*](../dev/ui-contract.md)), which the app's `web_search_add` and `web_search_remove` pass on as `{code, params}`. Besides these the ops answer `not_confirmed` and `bad_request`, and the app's `web_search_open_page` answers `open_failed {url}` when the system browser could not be asked to open a Tavily page. No code or param ever holds the key.

| Code | Params | Meaning |
|---|---|---|
| `web_search_not_offered` | none | This build does not offer web search (not released, and not a debug build) |
| `web_search_bad_key` | none | Not the form of a Tavily key (`tvly-`, then letters, digits, `-` and `_`, at most 200 characters) |
| `web_search_key_refused` | none | Tavily answered 401 or 403 to the key's check |
| `web_search_unreachable` | none | Tavily could not be reached through the lookup's address checks, or answered something else |
| `web_search_not_kept` | `os_store`, `locked` | The key store could not be read or written. `os_store`: the OS key store failed (not the key files); `locked`: it refused access (a locked macOS keychain) |

## Share setup codes (B only, Phase 2B)

Codes of the app's "Share an agent from this computer" commands (`share_detect`, `sharing_turn_on` (which replaced `share_create` in C44 part 3b), `share_key_save`, `ai_key_remove`, `share_check`, `share_openclaw_remove_defaults`, `share_openclaw_restore_settings`, `share_openclaw_put_back`; `apps/desktop/src-tauri/src/share_setup.rs`; epic #1191). Besides these the app passes on the setup library's `init_*` codes (`init_config_exists`, `init_fake_refused`, `init_bad_gateway_url`, `init_openclaw_lookup`, `init_bad_agent`, `init_hermes_bin_refused`, `init_openclaw_bin_refused`, `init_folder_failed`, `init_write_failed`), the system dialog's codes (`not_confirmed`, `confirm_too_fast`, `dialog_open`, `confirm_wait`, `confirm_timed_out`), `terms_not_accepted`, `not_built` (a registered command not built yet), `internal` (a task of the app failed), and discovery's `data_dir_ambiguous` (with both folders as params, passed on from the lookup).

| Code | Params | Meaning |
| --- | --- | --- |
| `share_already_set_up` | none | A connector is already set up in the folder; nothing was written |
| `share_not_set_up` | none | No connector setup there yet (a key or a check needs one) |
| `share_data_dir_outside_profile` | none | The connector's folder is not inside the user's profile (CN-15); nothing was written |
| `share_not_hermes` | none | The setup is neither Hermes nor OpenClaw (the test runtime): no AI key is saved for it |
| `share_check_busy` | none | A health check is already running (it starts the agent's programs and reaches the relay), also one the window stopped waiting for; try again when it is done |
| `share_check_timeout` | none | The health check did not answer within 90 s; it goes on, and another is refused until it ends |
| `share_openclaw_changed` | none | macOS (#1351): the OpenClaw program the setup screen offered, or the Node.js it runs on, no longer passes its check when the setup is written (gone, changed, or another Node.js would be taken now); nothing is written, and the screen looks again |
| `share_config_changed` | none | The setup file was edited by hand into a shape the app does not change (C16 part 2: it has no `[runtime.model]`, its `[runtime.model]` is not OpenRouter's or names a key file of the owner's own elsewhere, the file changed while it was written, or the result would not load; checked before the key is sent anywhere); nothing was written |
| `share_config_invalid` | none | The setup file could not be read, parsed or replaced |
| `share_detect_busy` | none | A detection is already running (each one starts two programs); try again when it is done |
| `share_key_empty` | none | The key is empty |
| `share_key_bad_format` | none | The key is not one token of visible ASCII of at most 512 characters |
| `share_key_write_failed` | none | The key file could not be written (the earlier key stays), or, for Hermes, the setup file could not be written after it; the key file was then put back to the earlier key, or removed when there was none, so the key in use stays |
| `share_ai_key_no_copies` | none | C16 part 3: `share_key_save` for an OpenClaw setup on Windows, where friends' copies are not available yet (`per_requester_windows_acl`, #668): the key was not sent and nothing was written. The app shows no key box there |
| `share_ai_key_refused` | none | C16 part 2: not an OpenRouter key (it does not start with `sk-or-`; never sent anywhere), or OpenRouter refused it (401 or 403 to `GET /api/v1/key`); nothing was written. No answer from OpenRouter is not a refusal: the key is saved |
| `share_ai_key_remove_failed` | none | C16 part 2: `ai_key_remove` could not remove the key file; it is still there |
| `share_defaults_not_removable` | none | #1516: `share_openclaw_remove_defaults` found nothing it may remove: the check refuses other gateway settings too, Codex is installed (or whether it is could not be learnt), the codex entry is not exactly onboard's shape, `skills.install` is not exactly `{"nodeManager": "npm"}`, `tools.profile` is not exactly `"full"`, or the list is no longer the one the question named; nothing was changed |
| `share_defaults_remove_failed` | none | #1516: removing OpenClaw's setup settings failed: the backup of `openclaw.json` could not be taken (nothing written), OpenClaw's `config patch` failed, a setting is still there after it, it changed anything else, or the record of the removal could not be written; the file was put back byte for byte as it was read (checked) and no record kept; the connector's log says which |
| `share_defaults_not_restored` | `backup` | #1516: removing OpenClaw's setup settings failed, and putting `openclaw.json` back as it was failed too (the write back failed or reads differently). `backup`: the ID of the backup taken before OpenClaw's command, which `share_openclaw_restore_settings` puts back; the connector's log says why |
| `share_restore_failed` | `cause`, `copy` | #1516: `share_openclaw_restore_settings` could not put `openclaw.json` back. `cause`: `disk_full`, `not_allowed` (Batonly may not write the file or its folder) or `other` (also: not a removal's backup of this config, refused before any question). `copy`: the path of the backup's copy, when known |
| `share_put_back_failed` | `cause`, `copy` | C61: `share_openclaw_put_back` ("Put them back", shown while sharing is off after putting back what sharing changed on the owner's own OpenClaw agents failed) failed again; nothing of the records was cleared, and it is tried again when the app starts and at the next stop. `cause`: `disk_full`, `not_allowed` (Batonly may not write the file or its folder) or `other` (also: a connector runs on the folder). `copy`: the path of the newest copy of `openclaw.json` Batonly keeps, when there is one; shown on that line only |
| `share_agent_id_taken` | `agent` | C44 part 3b: `sharing_turn_on` for a new OpenClaw setup, and OpenClaw already has an agent with the ID the app uses (`shared-agent`, as OpenClaw normalises IDs). `agent`: that agent's ID as written in its config. Nothing was asked or written |
| `share_nothing_ready` | `runtime?`, `why?`, `version?`, `version_problem?` | C44 part 3b: `sharing_turn_on` found no program ready to share. `runtime` (`openclaw` or `hermes`): the one found but not ready, OpenClaw first; absent when neither was found. C44 part 2b: when the press named a program (`program`, the one "Share your agent"'s line names), that program, which was not ready in the fresh detection (found or not); the other program is never set up in its place. Item 895: `why` `program_not_found` when the program named is OpenClaw and its settings are found but its program is nowhere Batonly looks ("Batonly can't find OpenClaw"). A0b (#68): `version` is the version text `share_detect` gave (when one was read) and `version_problem` is its `version_problem` value (below) when the version is one Batonly does not support yet, so the screen says Dee's words for it instead of "isn't set up yet". Nothing was asked |
| `share_openclaw_config_unreadable` | none | C44 part 3b: `sharing_turn_on` for a new OpenClaw setup could not read OpenClaw's config to tell whether the ID is taken. Nothing was asked or written |
| `turn_on_in_sharing_window` | none | C44 part 3b: `connector_keep_sharing` with `on: true` from `main`, when turning on would write the service unit (none yet, or a changed or unsafe one). Only the `sharing` window's `sharing_turn_on` does that. Nothing was asked or run |

## Share detection codes (B only, Phase 2B)

The values `share_detect` answers with (`daemon/detect.rs`, G2 #1171). `openclaw` and `hermes` are each absent when this computer has neither the program nor, for OpenClaw, its default profile's `openclaw.json`. The default profile is the one this process's environment gives (`OPENCLAW_STATE_DIR` and `OPENCLAW_CONFIG_PATH` move it, as for the connector). No value repeats text of `openclaw.json`; a version is the program's own, with every run of characters outside `[A-Za-z0-9._+-]` made one `-`, at most 64 characters. `version_problem` (A0b, #68; absent unless the version is one Batonly does not support yet): why it is not supported, so the app shows Dee's words naming the version found and the version that works. Never sent to A. `set_up` (#1490) is true when the connector's folder is set up already, by the same test `share_create` refuses on (`share_already_set_up`); the window then goes to that setup's check and never to a create. It says nothing of how or by what the folder was set up (the window or the command line).

| Code | Where | Meaning |
| --- | --- | --- |
| `missing` | `openclaw.config` | No `openclaw.json` |
| `found` | `openclaw.config` | There and readable |
| `unreadable` | `openclaw.config` | There, and not readable as JSON5 |
| `reviewed` | `verdict` | A release Batonly reviewed the lockdown against |
| `unchecked_allowed` | `verdict` | Not reviewed, and served because `connector.toml` has `allow_unreviewed_runtime_version = true` for that runtime |
| `not_supported` | `verdict` | Not served: not reviewed and not allowed that way, an OpenClaw older than the connector works with, or OpenClaw 2026.11.13 or later (refused with or without the setting) |
| `unknown` | `verdict` | No version, or it can't be established (a command that failed or did not finish): not served |
| `not_allowed_anyone` | `verdict` | Hermes (#1342): not run, because anyone using this computer can change the program or what it loads (written for every account, or on Windows a right of Everyone, Authenticated Users, Users or the like) |
| `not_allowed_other_account` | `verdict` | Hermes (#1342): not run, because another account owns, or another account or a group with other members can change, the program or what it loads |
| `not_allowed_cannot_tell` | `verdict` | Hermes (#1342): not run, because who else can change it can't be told (no Python environment, an access list that can't be read, groups from a directory service, a network volume, a link that can't be followed) |
| `not_allowed_unfinished` | `verdict` | Hermes (#1342): not run, because the check did not finish in time (a new find is refused; a setup that already runs is warned until the announced release, then refused). Not "can't tell": it may pass when the computer is less busy |
| `not_checked` | `verdict` | Hermes (#1342): not run, because the search's 90 s were used up first |
| `openclaw_too_new` | `version_problem` | OpenClaw newer than the version Batonly works with (or an unreviewed pre-release of it), or refused from 2026.11.13 on |
| `openclaw_too_old` | `version_problem` | OpenClaw older than the version Batonly works with |
| `openclaw_unreadable` | `version_problem` | OpenClaw's version can't be read |
| `hermes_unsupported` | `version_problem` | Hermes other than the reviewed commit (`b5f15a6d3188`), with a readable version |
| `hermes_unreadable` | `version_problem` | Hermes whose version or commit can't be read |

`hermes_found` (#1342) lists every Hermes the search looked at, in order (the one `connector.toml` names, `hermes` on `PATH`, then the usual folders: `~/.local/bin`, `/opt/homebrew/bin` and `/usr/local/bin`, on Windows `~\.local\bin`, `%LOCALAPPDATA%\hermes` and `%LOCALAPPDATA%\hermes\bin`), at most 5, each `{folder, version, verdict}`; `hermes` is the first that can be shared, else the first found. `folder` is for the person's own screen only and is never logged. A Hermes is run only after the trust check (connector.md § Who else can change the Hermes program) passes for it.

**Choosing the Hermes program (#1342):** `share_hermes_choose {from}`, `share_hermes_set {from}` and `share_hermes_saved` (`apps/desktop/src-tauri/src/share_hermes.rs`). `from` is `{from: "found", index}` (a row of the last search) or `{from: "window"}` (the system's file window, run in Rust); never a path. A choice is checked as a new program before it is run (`not_allowed_*` verdicts above); `share_hermes_set` writes only `[runtime] hermes_bin` and answers `{checked, saved}` with `saved` one of `restarted`, `next_start`, `not_restarted`, or null when nothing was saved (a program that can't be shared, or Cancel at "Use this Hermes program?", then `cancelled: true`). `share_hermes_saved` answers `{hermes, program}`, `program` being the program a start uses (`hermes_bin`, else the one the last start recorded in `hermes-last-program` beside `connector.toml`, else the first `hermes` on the sharing part's own `PATH`: its installed unit's, on Windows the user's) as `{folder, chosen, gone, verdict, warning, refused_from}` (`chosen`: it is `hermes_bin`; `warning`: `group`, `cannot_tell`, `unfinished`; `refused_from`: the release that will refuse it), or null when there is none. Each look runs the trust check only; `hermes --version` and git run only when the app keeps no version for that program (at the app's start, after a choice, or when the program, its folder or its git checkout changed); while another choice or check runs, or within a minute of the last check, it gives the last answer (null before the first) and never `share_hermes_busy`. Besides the codes below, a file window that can't open because another system dialog is open is `dialog_open` (§ the system dialog's codes above), and a failed task of the app is `internal`.

**The OpenClaw program on a Mac (#1351):** `share_openclaw_saved` (`apps/desktop/src-tauri/src/share_openclaw.rs`) answers `{openclaw, problem, refused}`: `openclaw` is whether the setup is an OpenClaw one on a Mac (elsewhere always false); `problem` is null, or the `problem` of the `openclaw_program` doctor code (§ Connector doctor codes) for the program and Node.js a start would use (`openclaw_bin` and `node_bin`, else what the sharing part's own `PATH` gives), judged as a start judges them; `refused` says a start refuses it (else it is warned). It reads and runs nothing, at most once a minute (else the last answer), and never carries a path. `share_detect` gives OpenClaw, on a Mac, `problem` (`program_not_found`, `node_not_found`); `share_create` writes the program and Node it offered, checked again, or refuses with `share_openclaw_changed`.

| Code | Where | Meaning |
| --- | --- | --- |
| `share_hermes_busy` | `share_hermes_choose`, `share_hermes_set`, `sharing_turn_on` | Another choice or check is running (one at a time, the saved program's check included) |
| `share_hermes_no_such_row` | `from: found` | No such row in the last search |
| `share_hermes_not_usable` | `from: window` | The file picked is not one Batonly can run |
| `share_hermes_changed` | `sharing_turn_on`, `share_hermes_set` | The program no longer passes the check made right before it is written |
| `share_hermes_settings_changed` | `share_hermes_set` | The sharing settings changed at the same moment: nothing written |
| `share_hermes_settings_unreadable` | `share_hermes_set` | The sharing settings can't be read, or are not a Hermes setup |
| `share_hermes_write_failed` | `share_hermes_set` | The settings could not be written (nothing changed) |
| `share_hermes_not_set_up` | `share_hermes_set` | Nothing is set up to change |

## Sharer pairing codes (app, Phase 2B)

Codes of the app's pairing as the sharer (`sharer_pair.rs`; G4b, G9). C60 (#1461) removed the app's commands that gave them (`sharer_pair_invite`, `sharer_pair_state`, `sharer_pair_decide`, `sharer_pair_cancel`) with the app's own codes `no_pairing_open` and `link_unavailable`; no screen had called them since C44 part 2. The `pair.*` rows are the connector's own, which `pair.invite`, `pair.decide` and `pair.state` still answer. `pair.invite` also answers `command_failed` when an unpairing or the relay erase is still running after 10 s, or the connector could not leave the relay. How a pairing that was opened ended is not a refusal: it is the `code` of `pair.state`, listed in [ui-contract.md § 2.2](../dev/ui-contract.md).

| Code | Params | Meaning |
| --- | --- | --- |
| `not_built` | none | The command is registered and not built yet; nothing was done |
| `pairing_in_progress` | none | `pair.invite`: another pairing, or this computer's key change, is using this computer |
| `key_rotation_running` | none | `pair.invite`: this computer's device key change was sent and is not finished |
| `identity_error` | none | `pair.invite`: this computer's keys can't be read |
| `peer_file_unreadable` | none | `pair.invite`: a paired device's record can't be read |
| `bad_name` | `field`, `max_chars` | `pair.invite`: the name is too long or not one line |
| `bad_relay` | none | `pair.invite`: this computer's relay address can't be used |
| `relay_unreachable` | none | `pair.invite`: the relay could not be reached; nothing was opened |
| `pair_ended` | none | `pair.decide`: that pairing has ended |
| `pair_not_asking` | none | `pair.decide`: no words wait for an answer, or they are other words |
| `pair_cancelled` | none | `pair.state`: the pairing was cancelled (the connector's code) |

## Own-devices codes (app, Phase 2B)

Codes of the app's own-devices confirmation for a subscription sign-in (G21 #1223). The app's own codes; the window words them.

| Code | Params | Meaning |
| --- | --- | --- |
| `own_devices_unwritable` | none | `share_own_devices`: the record could not be written in the connector's data folder (the app's own code) |

## Windows service codes (B only, Phase 2B)

Codes of the Windows per-user sign-in task (`service/windows.rs`; G7 #1177, G10w #1181). G7 adds its table here; the library's other service codes are under § Service codes, and `not_built` (the Phase 2B stubs) is in § Sharer pairing codes above.

The task answers with the codes of § Service codes: `path` is the task's name, `service_unit_foreign` and `service_unit_other_data_dir` are a task of that name Batonly did not write or one for another data folder, `service_unit_changed` a task whose triggers, account, actions or settings are no longer what Batonly wrote or Task Scheduler gave back at registration (the message names the first element that differs), `service_bad_path` also covers a `%` in a path and a program folder other accounts can change, or a copy with no installation mark (`install-mark.ini`) where none can be written, and `service_manager_failed` has `tool` `schtasks` with `status` `still_stopping` when a connector or its program still runs after a stop (for example one started in a terminal). A failed installer step leaves its reason in `installer.log` beside the record and `query` when Task Scheduler could not be asked. The task is one per Windows account (`Batonly Connector (<account id>)`). One `problem` is Windows' own:

| Code | `problem` | Meaning |
| --- | --- | --- |
| `service_bad_env` | `not_on_windows` | A variable was to be copied into the service (`--env`): a sign-in task has none of its own |

## Mode 2 proxy HTTP errors

Besides the 403 refusals above, the Mode 2 proxy answers the agent with these OpenAI-shaped errors (`{"error": {"message", "type", "code", "param": null}}`). None of them is a task reason; only `upstream_unreachable` and `upstream_failed` are transient. The Mode 1 proxy, which caps Mode 1 tasks on B's key ([usage.md § Mode 1 caps](usage.md#mode-1-caps), #284), answers with the same errors and the same 403 cap refusals (`cap_spend`, `cap_turns`, `cap_wall_clock`; never `key_*` or `upstream_budget`, since B's key errors pass through unchanged), and `no_cancelling_provider` is Mode 2's only. A starter task's session ([starter-tasks.md § 4.4](starter-tasks.md#44-the-session)) keeps its A-paid copy's Mode 2 routing, so it can also answer `no_cancelling_provider`; like the Mode 1 proxy, it never answers with `key_*` or `upstream_budget`.

| HTTP | `type` | `code` | When |
| --- | --- | --- | --- |
| 400 | `batonly_proxy` | `invalid_request` | Body is not a JSON object, `model` missing, bad `stream`, `max_tokens`, `max_completion_tokens` or `n`, `tools` not an array |
| 400 | `batonly_proxy` | `model_price_unknown` | No price is known for the model (or prices could not be fetched), so its spend cannot be capped. In Mode 1 only for a task with a spend cap; a Mode 1 task without one is served unpriced |
| 400 | `batonly_proxy` | `unsupported_parameter` | `models` fallback lists, `modalities` other than text, `prediction`; and, since OpenRouter's zero-data-retention routing does not cover them (#524): a non-empty `plugins`, any `web_search_options` or `preset`, a `model` naming a preset (`@…`) or ending `:online`, a `tools[]` entry whose `type` is not `function` (such as `openrouter:web_search`); a top-level field whose name differs from one the proxy reads or refuses only in case (`Provider`, `PLUGINS`), or any non-ASCII top-level field name (`toolſ`, which a decoder folding Unicode case reads as `tools`). Mode 1's pass-through proxy refuses the case variants, non-ASCII names and `models` too |
| 401 | `batonly_auth` | `proxy_unauthorized` | Missing or wrong per-task proxy secret |
| 403 | `batonly_proxy` | `shared_agent_tools` | A request of the Hermes shared profile (Mode 1's pass-through proxy too) that offers tools or anything acting like one: a non-empty `tools`, `functions` or `plugins`, any `web_search_options`, a `model` ending `:online` (any case), or an OpenRouter preset (any `preset`, or a `model` starting with `@` or naming `@preset`). Checked before the 400s above, so such a request gets this code, not `unsupported_parameter` (#438) |
| 403 | `batonly_task` | `task_ended` | The task's session has ended (stopped, or ended by the proxy without a task reason), or no task's session runs (the profile token between tasks, Mode 1 included). A session ended by a cap or key reason keeps answering with that reason's 403 instead, also after it closed. An OpenClaw per-requester copy's profile token gets these with **400** instead of 403 (same body), and so do its session's cap and key refusals and `probe_deferred`: OpenClaw holds a 401, 403 or 402 against the provider's key as a cooldown (instances.md § 5.3). Clients read the code, not the status |
| 403 | `batonly_proxy` | `probe_deferred` | Mode 1 only: the connector's readiness probe while the proxy holds it back from B's model, because the last probe sent there failed (a backoff from 30 s to 15 minutes; with per-requester copies, its own copy's, and a shared interval from 30 s to 5 minutes) or is still running. Nothing is spent; the gateway stays not ready ([usage.md § Mode 1 caps](usage.md#mode-1-caps) item 7). 400 for an OpenClaw per-requester copy |
| 404 | `batonly_proxy` | `unsupported_endpoint` | Anything but `POST /v1/chat/completions` |
| 404 | `batonly_proxy` | `no_cancelling_provider` | B's `[mode2] cancel_routing = "require"` and no provider that stops billing on a cut-off stream serves the model at its listed price (OpenRouter's 404 "No allowed providers are available"; other 404s pass through unchanged); no money is spent, the call counts as a turn, and the task goes on (#226) |
| 408 / 413 | `batonly_proxy` | `invalid_request` | Request body too slow or too large |
| 413 | `batonly_proxy` | `request_over_cap` | The request does not fit in what is left of the task's spend cap (its input estimate, or `n` choices of one output token, M2-06). Only this request is refused; nothing is spent, it counts as a turn, and the session goes on. When the agent's turn then ends with no call charged since, the task fails `cap_spend`, whatever the runtime reports ([usage.md § Cap enforcement](usage.md#cap-enforcement) item 5) |
| 502 | `batonly_upstream` | `upstream_unreachable` | The model provider could not be reached; the agent may retry |
| 502 | `batonly_upstream` | `upstream_failed` | The provider's response failed mid-body; the agent may retry |
| 504 | `batonly_proxy` | `upstream_timeout` | Mode 1 only: the connector's readiness probe sent to B's model got no full answer within the probe's timeout (1 minute by default). It counts as a failed probe (the backoff of `probe_deferred` follows); the gateway stays not ready ([usage.md § Mode 1 caps](usage.md#mode-1-caps) item 7) |

Inside a stream, the proxy ends with an SSE `data: {"error": …}` event: a task reason when it was killed, or `output_overrun` (`batonly_proxy`) when the model wrote far past `max_tokens`.

## Mode 2 privacy (B only)

B's connector uses these codes for its Mode 2 privacy routing ([usage.md § Cap enforcement](usage.md#cap-enforcement), **Privacy routing**, #524). They are never sent to A: they appear in `grant.issue` command results (`reason` and `params`, beside the human `error`), in B's log, and in the grant's audit log. None of them is a task reason. A task the proxy ends for `mode2_byok_seen` or `mode2_byok_unknown` ends `FAILED` `runtime_error`, not resubmittable, and A sees only the generic runtime-error wording (`detail` "B's agent failed the task"); the code is in B's log line and audit log only.

| Code | Params | When |
| --- | --- | --- |
| `mode2_model_without_zero_retention` | `model`, `cancelling_only`, and `tools: true` when the cause is tool support | The shared agent's model (`[mode2] model`) has no usable zero-retention endpoint on OpenRouter at or under its list price, or (`tools: true`) has some but none that supports tool calling (`tools` and `tool_choice` among its `supported_parameters`), where the agent's calls send tools: an OpenClaw shared agent, or any agent set up for Mode 3. A Hermes shared agent with no Mode 3 agent sends none, and is not asked for it. Usable: up (`status` not below 0) and not a Safety Retention endpoint, and, with `cancelling_only` (B's `cancel_routing = "require"`), none from a provider that stops billing when a stream is cut off. Every Mode 2 call (which always asks for `zdr: true`) could be refused, or land only on an endpoint that may keep prompts. A grant with mode 2 is not issued, new or a revision, and the connector does not start with that model |
| `mode2_model_not_listed` | `model` | OpenRouter's model list (`GET /api/v1/models`) does not list the shared agent's model (or lists it without a fixed per-token price, as for router models), so it has no list price and every Mode 2 call would be refused. Pick a model OpenRouter lists, by its exact ID. A grant with mode 2 is not issued, new or a revision, and the connector does not start with that model |
| `mode2_zero_retention_unknown` | `model` | OpenRouter's list of zero-retention endpoints (`GET /api/v1/endpoints/zdr`) could not be fetched or read (unreachable, not 2xx, slower than 10 s, over 8 MiB, not the expected list: no readable entry, or no entry with a `safety_retention` field), or an entry for the model could not be read, or OpenRouter's model list (`GET /api/v1/models`) could not be fetched or lists no priced model. A new grant with mode 2 is not issued (fail closed); a revision of a grant that already has mode 2, or its re-issue to a rotated key, goes through with a warning; at start it is only a warning |
| `mode2_byok_seen` | `model`, `providers`, `calls`, `source` (`response`, `generation` or `error`), `task_ended`, `stage` (`first`, `summary` or `late`) | Mode 2 calls of `model` went through A's own provider key, or one of their attempts did (`is_byok: true` in a response's usage, an upstream error, or the generation record, on the call or on one of its `provider_responses[]`), so B's agent's text reached A's provider account. Per model per proxy session (a task attempt): a `first` record at once at the first such call (`calls` 1, that call's providers), so a crash or restart can't lose it; a `summary` with the final usage record (`calls` counts them, `providers` names the providers OpenRouter reported, `source` is where the first was seen); and a `late` record for each one a lookup found after the final record. `task_ended` is true when one of them (the first: that call) ended the task |
| `mode2_byok_unknown` | `model`, `calls`, `task_ended`, `stage` | Only in a session that ends tasks on BYOK: for `calls` calls of `model`, whether A's own provider key was used could not be found out (no generation ID, or the generation record could not be fetched after every retry, or was still being fetched when the session ended, or its lookup was cancelled because the task had already ended for BYOK). The first ends the task (fail closed) and is recorded at once (`first`); the `summary` comes with the final record; `task_ended` is true when it ended the task |

## Friends' cards on the owner's key (B only, C16)

B's connector uses these codes for friends' cards that the owner's OpenRouter key pays for ([usage.md § Mode 1 caps](usage.md#mode-1-caps), item 8). The first is the `params.code` of a friend's card that ends `FAILED` `runtime_error` because no route is set, and the `error.code` of the readiness probe refused for the same cause. The others are B's log, at the start check and at the hourly refresh. The friend's slip for a card that ends with `friends_route_unset` is `agent_cannot_check` (`friendSlipOfCode`, for the friend's page, C36), and the owner gets a notice ([Connector warnings](#connector-warnings-b-only)).

| Code | Params | When |
| --- | --- | --- |
| `friends_route_unset` | none | No route is set: no model passed the start check (or it has not run yet), the hourly refresh cleared the route, or the route was last checked more than 24 hours ago. No friend's card starts |
| `friends_model_without_zero_retention` | none | At the start check or the hourly refresh: none of the models has a listed price and a strict zero-retention endpoint (with tool calling where the agent sends tools) |
| `friends_models_refused` | none | OpenRouter refused every model it was asked for at the start's test calls |
| `friends_route_unknown` | none | OpenRouter's price list or zero-retention list could not be had, at the start check or at the hourly refresh |

## The owner's notices about friends' cards (B only, C16 part 4)

Codes of B's connector (`orchestrator/friends_key.rs`, `daemon/friends_check.rs`) for the owner's notices about friends' cards. `friends_key_failed` is the `params.code` of a friend's card that ends `FAILED` after OpenRouter refused the owner's key on one of its calls; its slip for the friend is `agent_key_failed` (`friendSlipOfCode` in the app's `failure.ts`, for the friend's page, C36), and the owner gets a notice from the warning of the same name ([Connector warnings](#connector-warnings-b-only)). The others are the refusals of "Check again" (`friends.check`), which the app's `friends_check_again` passes on as `{code, params}`.

| Code | Params | When |
| --- | --- | --- |
| `friends_key_failed` | none | OpenRouter refused the owner's key on one of the card's calls (the warning says which cause) |
| `friends_check_busy` | none | `friends.check`: a check is running |
| `friends_check_too_soon` | `retry_after_s` | `friends.check`: the last check started less than 30 seconds ago; `retry_after_s` is the wait, at least 1 |
| `friends_not_served` | none | `friends.check`: the connector serves no friends' cards on the owner's key |

## A friend's card at its limits (C28)

The `params.code` of a friend's card (one with a card ID) that ends `FAILED` at one of its limits ([card.md § Limits](card.md#limits); `orchestrator/card_limits.rs`), beside the task reason, which is unchanged. A code the end already names (`friends_key_failed`, or the end's own) is kept. The friend's page has a slip for each code (`apps/friend-page/src/hands/moment.mjs`); passing a card's `params.code` to it is C67's (#1468).

| Code | Params | When |
| --- | --- | --- |
| `limit_cost` | none | The card ended `cap_spend`: it reached its spend limit |
| `limit_time` | none | The card ended `cap_wall_clock`: it ran out of its time, at most `ADMISSION_WALL_CLOCK_S` |

## B command results and errors (B only)

What B's connector answers to a command from B's own tools (the CLI, the desktop app, the control API, #387, #399). These are never sent to A and are not task reasons. A refused command is `{"ok": false, "code": <code>, "error": <English>, "params": {…}}`:

- `code` is the one stable field. A tool branches on it and words it itself; `error` is for a person reading a terminal and is never parsed. `params` holds data, never words.
- Until Phase 3 the same value is mirrored in `reason`, because older CLIs and desktop builds read that name. A reader takes `code` first, then `reason`. The mirror is removed in Phase 3.
- A code never changes its meaning and is never reused. A reader that does not know a code shows the generic failure with the `error` text.
- "Send again" says whether the same command can be sent again and may succeed.
- Every refusal comes from one helper in the connector, so every row below is sent as `code` (and mirrored in `reason`). A refusal with no more specific code is `command_failed`.

The table is the whole set of codes B emits in command results, including those that other sections describe (`starter_*` in [Starter tooling codes](#starter-tooling-codes-b-only), `mode2_*` in [Mode 2 privacy](#mode-2-privacy-b-only), `lapsed`). A's code table holds the same list (`batonly-client` `model::reason::B_COMMAND_CODES`), and a test fails if the two differ.

| Code | Command(s) | Params | Meaning | Send again |
| --- | --- | --- | --- | --- |
| `lapsed` | any command that must not run late: every command that carries `confirmed: true` (5 minutes; a minute for re-verification, `starter.*` that raises exposure and own-device marking) | none | The command waited more than its limit in the queue, or is dated after now, so nothing was changed | yes |
| `queue_full` | any | none | Too many commands are waiting for the connector, so this one was not queued; a command that makes B safer (revoke, stop, pause, unpair) is never refused for load | yes, in a moment |
| `superseded` | any slow command naming a peer (`grant.issue`, `reverify.*`, `peer.confirm`, `peer.own.set`) | none | A revoke of the same device was committed while this command waited, so it was finished without running and nothing was changed. A `grant.issue` that had already started is refused the same way when it reaches the store (a revoke, an unpair or an unfinished revoke came first): nothing is stored, and what it made on the way is undone; other started commands are not finished this way | yes, after the revoke, if still wanted |
| `stale_revision` | `grant.issue` | none | The grant stored for this device is already at a revision that is not older than the one issued, so this one was not stored and nothing was sent to A. Look at the grant again, then issue again | yes, after looking |
| `command_failed` | any | none | The connector failed running the command (an internal fault), or the command failed with no more specific code. `sharing.lookups_on` (C27) sends it with `problem: not_yet` until C74 (#1622) lands: switching lookups on is held, and nothing is written | maybe; see the connector log |
| `unknown_command` | any | none | The connector does not know this `op` (a tool newer than the connector) | no |
| `bad_request` | `grant.*`, `instance.*`, `task.deny`, `config.update`, `config.undo`, `skill.*`, `sharing.something_else_*` | `member` (`task.deny`: `note`) | The command is missing a field or has a bad one (a grant request that does not parse, `instance export` without `--out`, a `config.undo` `backup_id` the connector does not list, a decline's `note` that is not a text, is over 500 characters after trimming, or holds a control or invisible character other than a line feed) | no, fix the command |
| `no_task_named` | `task.approve`, `task.deny`, `task.stop` | none | The command names no task | no |
| `unknown_task` | `task.approve`, `task.deny` | none | No task has this ID | no |
| `not_awaiting_approval` | `task.approve`, `task.deny` | `state` | The task is not waiting for B's decision (withdrawn, answered elsewhere, or past its deadline) | no |
| `wrong_state` | `task.approve`, `task.deny` | `state` | The task changed state while the decision was made | no |
| `view_required` | `task.approve` | none | An approval names no view; the tool is older than the connector | no, update the tool |
| `view_changed` | `task.approve` | none | The request changed since B was shown it | yes, after showing the new one |
| `files_not_shown` | `task.approve` | `files` | Some of the request's files were not shown yet | yes, once they are |
| `unseen_not_acknowledged` | `task.approve` | none | Part of the request cannot be shown and B did not acknowledge that | yes, with the acknowledgement |
| `unknown_grant` | `task.approve`, `task.deny` | none | The task's grant is gone | no |
| `runtime_not_ready` | `task.approve` | none | B's agent runtime is not ready to run the task | yes, in a moment |
| `sharing_paused` | `task.approve` | none | B paused sharing, so nothing can be approved; the connector has already canceled the task | no: A sends it again as a new task once B resumes |
| `peer_unverified` | `task.approve` | none | The pair is unverified on B (a safety-words check failed or did not finish); an approval that would have started the task is refused and the connector has already canceled it (an answer to a running task's question does not return this code) | no: A sends it again after the safety words are compared |
| `peer_key_unusable` | `task.approve`, own-device marking, `grant.issue`, `grant.preview` | none | B holds a pin of the other device whose key cannot be used | no, pair again |
| `store_error` | `task.approve`, `task.deny`, `config.update`, `config.undo`, `skill.*`, `sharing.something_else_*` | none | B's store could not be read or written | maybe |
| `skill_not_found` | `skill.switch_on` | none | No skill of that name is in the skill folders of B's own OpenClaw or Hermes (C19) | after looking |
| `skill_not_offerable` | `skill.switch_on` | none | The skill can't be offered: it has other files than its `SKILL.md`, or its text, size or shape is refused (#427's rule); `skill.list` says which | no |
| `skills_too_many` | `skill.switch_on` | none | With this skill on, the skills switched on would be more than 32, or too long together for the model's prompt | after switching one off |
| `audit_error` | `task.approve`, `task.deny` | none | The audit entry could not be written; the state change may already have been committed | maybe: if the task is still listed, try again |
| `grant_error` | `task.approve`, `task.deny` | none | The grant could not be read or applied | maybe |
| `revocation_in_progress` | `grant.revoke`, `task.approve` | none | A revocation of this grant is already running; `grant list` shows it as revoking | yes, when it has finished |
| `rotation_under_way` | `grant.issue` (a new grant, a narrowing, a renewal), `grant.preview` | none | B's connector is changing its own device key (#279): from step 3a (serving stopped) until step 8 reopens serving, and for a peer whose grant still waits to be re-issued, no grant is issued or changed. `grant revoke` is never refused for this ([provider-key-rotation.md § Grant commands during a rotation](provider-key-rotation.md#grant-commands-during-a-rotation)) | yes, when the key change has finished (`batonly identity rotation` shows where it is) |
| `revoke_reason_reserved` | `grant.revoke` (`--reason`) | none | The reason is one the connector keeps for itself (`peer_unpaired`, `peer_key_rotated`, `provider_key_rotated`; compared without case and surrounding blanks): tasks ended with it would carry a code A reads as the connector's own doing. Nothing was revoked | yes, with another reason or none |
| `no_peer_named` | `peer.remove`, own-device marking, re-verification, `grant.issue`, `grant.preview` | none | The command names no paired device | no |
| `no_session_named` | re-verification, pairing | none | The command names no session | no |
| `check_not_in_browser` | `reverify.start`; `reverify.respond` with `accept: true` | none | The device joined in a browser (an invite link let it in, `joined_by_link`) and this build does not offer the six-word check there (`six_words::BROWSER_SIX_WORD_CHECK`, off for the beta: Sam, 15 Dec; C40). Nothing was sent; a decline (`accept: false`) still goes. The app offers no check to such a device (`peers.list` has no `browser_check`), and a request such a device sends is declined at once and never shown as a prompt, so no app press meets it: only a terminal command or a hand-made one does; `error` is Dee's sentence "A six-word check isn't possible in a browser yet." | no |
| `unpairing_names_no_pin` | `peer.remove` | none | The unpairing names no pin; it was not made by `batonly pair remove` | no, run `batonly pair remove` again |
| `own_device_not_paired` | own-device marking | none | The device is not paired | no |
| `own_device_pair_ending` | own-device marking | none | The pair is ending | no |
| `own_device_pair_unverified` | own-device marking | none | The pair is not verified | yes, after verifying |
| `own_device_old_safety_code` | own-device marking | none | The pair was verified with the old (version 1) safety code | yes, after verifying again |
| `own_device_record_unreadable` | own-device marking | none | B's record of the pair cannot be read | no |
| `own_device_pair_changed` | own-device marking | none | The pair changed since the person confirmed | yes, confirm again |
| `own_device_no_confirmation` | own-device marking | none | No fresh confirmation by the person | yes, confirm |
| `own_device_not_saved` | own-device marking | none | The mark could not be saved | maybe |
| `per_requester_not_served` | `connector run` (start); the copies builder | none | An agent has `isolation = "per_requester"` with a runtime that does not serve copies from `connector run` (the fake runtime, test-only), or the copies' inputs are missing. OpenClaw and Hermes are served since the lift (#425, B5j) | no, until the setting is removed |
| `per_requester_copies_remain` | `connector run` (start) | none | No agent has `isolation = "per_requester"`, but the store still holds copies (live, retained, held, suspended or failed): the connector does not start over them. The message names the counts by state and the three ways out: set `per_requester` again and revoke the grants; wait for retention to end; or delete them now with `instance purge` or `relay erase` | no, until the copies are gone |
| `no_copies` | `instance.*` | none | No agent of this connector has `isolation = "per_requester"` | no |
| `not_ended` | `instance.*` | `state` | The copy is not ended | yes, once it is |
| `rotation_held` | `instance.purge` | `keep_until` | A held copy is kept until a date | yes, after it |
| `has_open_tasks` | `instance.purge`, `instance.reset` | `open_tasks` | The copy has tasks open | yes, when they end |
| `disk_low` | `instance.*` | `free_mb`, `min_free_mb` | Not enough free disk to make a copy | yes, after freeing space |
| `create_failed` | `instance.*` | `code`, `params` (an instances.md § 4.1 failure code) | The copy could not be created | maybe |
| `export_failed` | `instance.export` | `detail_code` | The export could not be written | maybe |
| `out_dir_unsafe` | `instance.export` | `path` | The target is not a new private directory | yes, with another |
| `instance_full` | `instance.*` | `bytes`, `limit_bytes` | The copy is at or over `max_instance_mb` | yes, after export, reset or a higher limit |
| `mixed_payer` | `grant.issue` | `modes` | Modes 1 and 2 together on a per-requester agent | no, change the grant |
| `mode_not_served` | `grant.issue` | `mode` | The connector cannot serve that mode | no |
| `starter_needs_a_paid` | `grant.issue` | none | See [Starter tooling codes](#starter-tooling-codes-b-only) | no |
| `starter_out_of_range` | `grant.issue` | none | Same section | no |
| `starter_key_missing` | `grant.issue` | none | Same section | no |
| `starter_not_kept` | `grant.issue` | none | Same section | no |
| `starter_audit_failed` | `starter.*` | none | Same section | maybe |
| `starter_unknown_requester` | `starter.reset` | none | Same section | no |
| `starter_unknown_agent` | `starter.reset` | none | Same section | no |
| `starter_bad_budget` | `starter.set_budget` | none | Same section | no |
| `starter_store_error` | `starter.*` | none | Same section | maybe |
| `mode2_model_without_zero_retention` | `grant.issue` | see [Mode 2 privacy](#mode-2-privacy-b-only) | Same section | no |
| `mode2_model_not_listed` | `grant.issue` | see same | Same section | no |
| `mode2_zero_retention_unknown` | `grant.issue` | see same | Same section | maybe |
| `not_confirmed` | every command that needs B's yes (`CONFIRM_POLICY` in the connector's `daemon/commands.rs`; [connector.md](../dev/connector.md), *Commands that need your yes*) | none | The command does not carry `confirmed: true` (the boolean), so nothing was changed. A `batonly` or desktop app built before #387 PR E2 does not send it | yes, confirmed; an old tool must be updated first |
| `busy` | `relay.erase` | none | Another erase or an unpairing is running | yes, later |
| `preview_changed` | `relay.erase`, `config.update`, `config.undo`, `sharing.lookups_on`, `sharing.lookups_off` | none | What would be erased changed since the preview; for `config.update`, `connector.toml` (or the patch) is not the one `config.diff` previewed as `preview_id` (edited by hand meanwhile), and for both config writes, the file changed while the command wrote it: nothing written | yes, from a new preview |
| `config_invalid` | `config.update`, `config.undo`, `sharing.lookups_on`, `sharing.lookups_off` | `problem`, `key` | See [Config read codes](#config-read-codes-b-only) | no, fix the patch |
| `config_key_refused` | `config.update`, `config.undo` | `key` | Same section | no |
| `config_secret_refused` | `config.update`, `config.undo` | `key` | Same section | no |
| `config_write_failed` | `config.update`, `config.undo`, `sharing.lookups_on`, `sharing.lookups_off` | `path` | Same section | maybe |
| `relay_unreachable` | `relay.erase` | `purge_sent` | The relay could not be reached; a request sent and not answered may have erased | yes |
| `relay_refused` | `relay.erase` | `relay_code` | The relay refused or failed | maybe |
| `error` | `relay.erase` | `message`, `tasks_ended`, `pairs_kept`, `purge_sent` | A local step failed; nothing was forgotten, or the record was not saved | yes, run it again |

`erased` is the `code` of a successful `relay.erase` (`"ok": true`), not a refusal, so it is not in the table.

Reserved for the lane executor (#289): `busy` on other commands. It is added to this table when the connector sends it.
