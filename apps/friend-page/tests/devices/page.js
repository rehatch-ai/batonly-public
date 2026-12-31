// Draws the table of a card (C36) for tests/devices.mjs, with a pretend owner's computer the test drives: what the page
// sends is kept in window.sent, and window.feed(task) is the engine's answer. Tests only.
import { mountHands } from "/src/hands/hands-view.mjs";
import { mountList } from "/src/list/list-view.mjs";
import { createListState, screen, step } from "/src/list/list-model.mjs";

const root = document.getElementById("app");
const CARDS = {
  filled: { id: "trip-plan", title: "Plan a trip", pieceTitle: "Your trip plan", sentence: [{ text: "Plan a " }, { gap: "length", options: ["3-day", "week-long"], value: "3-day" }, { text: " trip." }] },
  empty: { id: "trip-plan", title: "Plan a trip", pieceTitle: "Your trip plan", sentence: [{ text: "Plan a " }, { gap: "length", options: ["3-day", "week-long"], value: "" }, { text: " trip." }] },
  // One long sentence, no notes: its front is taller than its face at every screen size.
  tall: { id: "trip-plan", title: "Plan a trip", pieceTitle: "Your trip plan", sentence: [{ text: "Plan a long trip with a stop in every town along the coast, then come back by train and write down what to pack for each day and who to call when the plan changes and how to get home." }, { gap: "length", options: ["3-day", "week-long"], value: "3-day" }, { text: "." }] },
};
let hands = null;
window.sent = [];

window.draw = (card = "filled", { agreed = null, task = null } = {}) => {
  hands?.destroy();
  root.replaceChildren();
  window.sent = [];
  let n = 0;
  hands = mountHands(root, { card: CARDS[card], task, ownerName: "Sam", agreed, send: (m) => window.sent.push(m), newId: () => `t${++n}`, onSave() {} });
};
// The engine's answer about the card last passed (its task id is the one the pass sent).
window.feed = (task) => {
  const id = window.sent.filter((m) => m.type === "pass_card").at(-1)?.id;
  hands.receive({ type: "task", task: { cardId: "trip-plan", versions: [], reason: null, cause: null, question: null, ...task, id } });
};
// The list of cards with its bottom line ("Terms", "Forget this browser"), and its Forget question.
window.drawList = (which = "list") => {
  hands?.destroy();
  hands = null;
  root.replaceChildren();
  const view = mountList(root, { onOpen() {}, onForget: () => new Promise(() => {}) });
  let s = createListState({ ownerName: "Sam" });
  s = step(s, { type: "cards", ownerName: "Sam", somethingElse: true, cards: [{ id: "trip-plan", title: "Plan a trip", sentence: [{ text: "Plan a trip." }] }] });
  s = step(s, { type: "presence", reachable: true, sharingOn: true, paused: false, ownerName: "Sam" });
  view.draw(screen(s), s.ownerName);
  if (which === "forget") root.querySelector(".forget-link").click();
};
window.ready = true;
