// Draws the list of cards and the page's one-sentence screens (C33, #1434) into `root`, from list-model.mjs. Plain
// DOM, text only: every word, the owner's name and every card title go in as text, never as markup; the one link is
// the page's own "Terms" path, never an address that came from a link, a card or the owner's computer.
//
// The list is built once and then changed in place, so focus stays on the row it was on, and the line at the top,
// "Sam's agent is off right now.", sits in a polite live region that is always there: when the agent goes off while
// the page is open, the line's arrival is read out once; when it comes back, the line empties and nothing is read
// (Dee, 15 Dec). The dot is hidden from screen readers; the line says the state in words.

import { mountGlove as mountGloveDefault } from '../glove/glove-view.mjs';
import { mountForget } from '../key/forget-view.mjs';
import { wordmark } from '../brand/wordmark.mjs';
import { TERMS_PATH } from './settings.mjs';

/**
 * @param {HTMLElement} root
 * @param {{onOpen?: (card: object, taskId?: string) => void, onForget?: () => Promise<unknown>}} [callbacks]
 *   `onOpen(card, taskId)`: a row was pressed (a "Your cards" row gives its own task's ID too) (C34 shows that card). `onForget`: "Forget this browser" was confirmed (C32's
 *   `forgetBrowser`); without it the link is not shown. `onTryAgain`: "Try again" was pressed on the screen saying the
 *   page cannot read what came (#861), so the page asks the owner's computer for its cards again.
 */
export function mountList(root, { onOpen, onForget, onTryAgain, mountGlove = mountGloveDefault } = {}) {
  const doc = root.ownerDocument;
  const el = (tag, cls, text) => {
    const n = doc.createElement(tag);
    if (cls) n.setAttribute('class', cls);
    if (text !== undefined) n.textContent = text;
    return n;
  };

  let kind = null;
  let parts = null; // the list's elements, while the list is shown
  let shownName = null;

  function buildList(s) {
    const section = el('section', 'card-list');
    const offLine = el('p', 'off-line');
    offLine.setAttribute('role', 'status');
    offLine.setAttribute('aria-live', 'polite');
    offLine.setAttribute('aria-atomic', 'true');
    // The paused line (C36): its own polite live region, always there, written only when its words change.
    const badLinkLine = el('p', 'bad-link-line'); // #1791: a cut-off link, the kept list under it
    const pausedLine = el('p', 'paused-line');
    pausedLine.setAttribute('role', 'status');
    pausedLine.setAttribute('aria-live', 'polite');
    pausedLine.setAttribute('aria-atomic', 'true');
    const heading = el('h1', 'agent-name');
    const dot = el('span', 'agent-dot');
    dot.setAttribute('aria-hidden', 'true');
    const name = el('span', 'agent-name-text');
    heading.append(dot, name);
    // "Your cards" (C39): a heading, a row for each card the friend passed, and the line about pieces. Empty, it takes
    // no room and is hidden.
    const mine = el('section', 'your-cards');
    mine.hidden = true;
    const mineHeading = el('h2', 'your-cards-heading');
    const mineRows = el('ul', 'mine-rows');
    const piecesLine = el('p', 'pieces-line');
    mine.append(mineHeading, mineRows, piecesLine);
    const question = el('p', 'list-question');
    const taskLine = el('p', 'task-line');
    const rows = el('ul', 'card-rows');
    const line = el('p', 'bottom-line');
    const lineText = el('span', 'bottom-line-text');
    const terms = el('a', 'terms-link', s.terms);
    terms.setAttribute('href', TERMS_PATH);
    terms.setAttribute('target', '_blank');
    terms.setAttribute('rel', 'noopener noreferrer');
    line.append(lineText, doc.createTextNode(' '), terms);
    // The owner lends nothing on this link (#861): Dee's sentences in the rows' place. Hidden while there are rows.
    const nothing = el('div', 'nothing-yet');
    nothing.hidden = true;
    const nothingLine = el('p', 'nothing-line');
    nothing.append(nothingLine);
    section.append(pausedLine, offLine, badLinkLine, heading, mine, question, taskLine, rows, nothing, line);
    root.replaceChildren(wordmark(doc), section);
    return { section, badLinkLine, pausedLine, offLine, dot, name, mine, mineHeading, mineRows, piecesLine, question, taskLine, rows, nothing, nothingLine, line, lineText, terms, rowEls: new Map(), mineEls: new Map(), forget: null };
  }

  function mountForgetLink(ownerName) {
    if (!onForget) return;
    parts.forget = mountForget({ line: parts.line, page: root, ownerName, onForget });
  }

  function drawRows(rows) {
    const keep = new Map();
    const list = [];
    for (const r of rows) {
      let item = parts.rowEls.get(r.id);
      if (!item) {
        const li = el('li', 'card-row');
        const b = el('button', 'card-row-button');
        b.setAttribute('type', 'button');
        b.setAttribute('data-card', r.id);
        b.addEventListener('click', () => onOpen?.(item.card));
        li.append(b);
        item = { li, b, card: r.card };
      }
      item.card = r.card;
      if (item.b.textContent !== r.title) item.b.textContent = r.title;
      keep.set(r.id, item);
      list.push(item.li);
    }
    // Rows that went (a card switched off) leave; the others keep their elements, so a focused row keeps focus.
    for (const [id, item] of parts.rowEls) if (!keep.has(id)) item.li.remove();
    list.forEach((li, i) => {
      if (parts.rows.childNodes[i] !== li) parts.rows.insertBefore(li, parts.rows.childNodes[i] ?? null);
    });
    parts.rowEls = keep;
  }

  // A "Your cards" row: a button with the holder's glove (decoration, hidden from screen readers), the card's name and
  // where it is. Rows are kept by task, so a focused row keeps its focus when its words change.
  function drawMine(s, ownerName) {
    const list = s.mine ?? [];
    parts.mine.hidden = list.length === 0;
    if (parts.mineHeading.textContent !== (s.yourCards ?? '')) parts.mineHeading.textContent = s.yourCards ?? '';
    const keep = new Map();
    const lis = [];
    for (const r of list) {
      let item = parts.mineEls.get(r.id);
      if (item && (item.side !== r.side || item.ownerName !== ownerName)) {
        item.glove.destroy();
        item.glove = mountGlove(item.gloveBox, { side: r.side, ownerName, small: true });
        item.side = r.side;
        item.ownerName = ownerName;
      }
      if (!item) {
        const li = el('li', 'mine-row');
        const b = el('button', 'mine-row-button');
        b.setAttribute('type', 'button');
        b.setAttribute('data-card', r.cardId);
        const gloveBox = el('span', 'mine-glove');
        const title = el('span', 'mine-title');
        const where = el('span', 'mine-where');
        b.append(gloveBox, title, where);
        b.addEventListener('click', () => onOpen?.(item.card, r.id)); // the row's own task (the card may have a newer one)
        li.append(b);
        item = { li, b, title, where, gloveBox, side: r.side, ownerName, glove: mountGlove(gloveBox, { side: r.side, ownerName, small: true }), card: r.card };
      }
      item.card = r.card;
      if (item.title.textContent !== r.title) item.title.textContent = r.title;
      if (item.where.textContent !== r.where) item.where.textContent = r.where;
      keep.set(r.id, item);
      lis.push(item.li);
    }
    for (const [id, item] of parts.mineEls) if (!keep.has(id)) { item.glove.destroy(); item.li.remove(); }
    // A row that moves loses its focus in the browser: the focused row is given it back.
    const focused = [...keep.values()].find((it) => it.b === doc.activeElement)?.b ?? null;
    lis.forEach((li, i) => {
      if (parts.mineRows.childNodes[i] !== li) parts.mineRows.insertBefore(li, parts.mineRows.childNodes[i] ?? null);
    });
    if (focused && doc.activeElement !== focused) focused.focus();
    parts.mineEls = keep;
    if (parts.piecesLine.textContent !== (s.piecesLine ?? '')) parts.piecesLine.textContent = s.piecesLine ?? '';
  }

  function drawList(s, ownerName) {
    // The list comes while the friend is on "Try again" (#861): the focus goes to the first row, not the page.
    const fromTry = kind !== 'list' && doc.activeElement?.getAttribute?.('data-code') === 'unreadable';
    if (kind !== 'list') {
      parts = buildList(s);
      kind = 'list';
      shownName = undefined;
    }
    if (parts.name.textContent !== s.agentName) parts.name.textContent = s.agentName;
    if (s.dot) parts.dot.setAttribute('data-state', s.dot);
    else parts.dot.removeAttribute('data-state');
    parts.dot.hidden = !s.dot;
    // The live region is changed only when its words change, so the line is read once. It is never hidden: a region
    // shown and filled at the same moment is not read out reliably. Empty, it takes no room (list.css).
    const badLink = s.badLinkLine ?? '';
    if (parts.badLinkLine.textContent !== badLink) parts.badLinkLine.textContent = badLink;
    const paused = s.pausedLine ?? '';
    if (parts.pausedLine.textContent !== paused) parts.pausedLine.textContent = paused;
    if (parts.offLine.textContent !== s.offLine) parts.offLine.textContent = s.offLine;
    drawMine(s, ownerName);
    if (parts.question.textContent !== s.question) parts.question.textContent = s.question;
    const taskLine = s.taskLine ?? '';
    if (parts.taskLine.textContent !== taskLine) parts.taskLine.textContent = taskLine;
    parts.taskLine.hidden = taskLine === '';
    drawRows(s.rows);
    if (fromTry) (parts.rowEls.values().next().value?.b ?? parts.name).focus?.();
    const nothingLine = s.nothingLine ?? '';
    parts.nothing.hidden = nothingLine === '';
    parts.question.hidden = (s.question ?? '') === '';
    if (parts.nothingLine.textContent !== nothingLine) parts.nothingLine.textContent = nothingLine;
    if (parts.lineText.textContent !== s.bottomLine) parts.lineText.textContent = s.bottomLine;
    if (shownName !== ownerName) {
      // The question "Forget this browser" asks names the owner: mount it again with the new name, unless the friend
      // is answering it right now (the line is hidden then); it takes the new name the next time.
      if (!parts.line.hidden) {
        const hadFocus = parts.forget && doc.activeElement === parts.forget.link;
        parts.forget?.destroy();
        parts.forget = null;
        mountForgetLink(ownerName);
        if (hadFocus) parts.forget?.link.focus();
        shownName = ownerName;
      }
    }
  }

  // A screen with a title and a sentence (C39), or only one of them: the title is the page's heading (`h1`, no full
  // stop), the sentence a paragraph under it. The button Dee gave `invite.replaced` ("Use it here") is drawn by C14.
  function drawSentence(s) {
    const key = `sentence:${s.code}\n${s.title ?? ''}\n${s.text ?? ''}\n${s.tryAgain ?? ''}`;
    if (kind === key) return;
    parts?.forget?.destroy();
    parts = null;
    const kids = [wordmark(doc)];
    if (s.title) {
      const h = el('h1', 'page-title', s.title);
      h.setAttribute('data-code', s.code);
      h.tabIndex = -1;
      kids.push(h);
    }
    if (s.text) {
      const p = el('p', 'page-sentence', s.text);
      p.setAttribute('data-code', s.code);
      p.tabIndex = -1;
      kids.push(p);
    }
    if (s.tryAgain) {
      // The one button Dee gave this screen ("Try again", #861), under the sentence.
      const b = el('button', 'page-button', s.tryAgain);
      b.setAttribute('type', 'button');
      b.setAttribute('data-code', s.code);
      b.addEventListener('click', () => onTryAgain?.());
      kids.push(b);
    }
    root.replaceChildren(...kids);
    kind = key;
  }

  return {
    /** @param {ReturnType<import('./list-model.mjs').screen>} s @param {string|null} [ownerName] */
    draw(s, ownerName = null) {
      if (s.kind === 'list') return drawList(s, ownerName);
      if (s.kind === 'sentence') return drawSentence(s);
      if (kind !== 'blank') {
        parts?.forget?.destroy();
        parts = null;
        root.replaceChildren();
        kind = 'blank';
      }
    },
    destroy() {
      parts?.forget?.destroy();
      parts = null;
      kind = null;
    },
  };
}
