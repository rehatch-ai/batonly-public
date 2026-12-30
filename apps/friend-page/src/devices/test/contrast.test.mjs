// Contrast is checked for the purple and the tag names (C41, #1442), against WCAG 2.2's 4.5:1 for ordinary text, on
// the background each is drawn on. Also the grey of the slide's hint and the terms line, and black on the pale red
// slip. The colours are read from where they are set (card.css, glove/tokens.mjs, hands.css), not copied.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { COLOURS } from '../../glove/tokens.mjs';

const read = (rel) => readFileSync(new URL(rel, import.meta.url), 'utf8');
const CARD_CSS = read('../../card/card.css');
const HANDS_CSS = read('../../hands/hands.css');
const GLOVE_CSS = read('../../glove/glove.css');
const LIST_CSS = read('../../list/list.css');

function luminance(hex) {
  const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255).map((v) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}
export function contrast(a, b) {
  const [x, y] = [luminance(a), luminance(b)].sort((p, q) => q - p);
  return (x + 0.05) / (y + 0.05);
}
const AA = 4.5;

test('the formula: black on white is 21:1, white on white 1:1', () => {
  assert.equal(contrast('#000000', '#ffffff').toFixed(2), '21.00');
  assert.equal(contrast('#ffffff', '#ffffff'), 1);
});

test('the purple of the gaps on the white card', () => {
  const purple = CARD_CSS.match(/--gap-purple:\s*(#[0-9a-f]{6})/i)?.[1];
  assert.equal(purple, '#5546e8');
  assert.match(CARD_CSS, /\.card \{ color: #000; background: #fff;/);
  assert.ok(contrast(purple, '#ffffff') >= AA, `${purple}: ${contrast(purple, '#ffffff').toFixed(2)}`);
});

test('every name on a glove tag, on the tag\'s white', () => {
  assert.match(GLOVE_CSS, /\.glove-tag \{[^}]*background: #fff; color: var\(--glove-name\)/);
  for (const [side, set] of Object.entries(COLOURS)) {
    const c = contrast(set.name, '#ffffff');
    assert.ok(c >= AA, `${side} ${set.name}: ${c.toFixed(2)}`);
  }
});

test('the grey of the hint and the terms line, and black on the pale red slip', () => {
  const grey = HANDS_CSS.match(/\.slide-hint, \.hands \.hands-pass \.terms-line \{[^}]*color: (#[0-9a-f]{6})/i)?.[1];
  assert.equal(grey, '#595959');
  assert.ok(contrast(grey, '#ffffff') >= AA);
  const red = HANDS_CSS.match(/\[data-tone="red"\] \{ background: (#[0-9a-f]{6})/i)?.[1];
  assert.equal(red, '#fdecec');
  assert.ok(contrast('#000000', red) >= AA);
});

test('the grey line under a sentence screen\'s button (C39), on the page\'s white', () => {
  const grey = LIST_CSS.match(/\.page-note \{[^}]*color: (#[0-9a-f]{6})/i)?.[1];
  assert.equal(grey, '#595959');
  assert.ok(contrast(grey, '#ffffff') >= AA);
});
