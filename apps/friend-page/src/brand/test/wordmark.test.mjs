// The Batonly wordmark is an inline SVG drawn from the site's own mark: no image file, no request, no outside address,
// and each mount gets its own clip and gradient ids so a list and a card can both carry it.
import test from 'node:test';
import assert from 'node:assert/strict';
import { createFakeDocument } from '../../hands/test/fake-dom.mjs';
import { wordmark } from '../wordmark.mjs';

test('an inline Batonly wordmark: role and name, no image, no reference to another address', () => {
  const { doc } = createFakeDocument();
  const svg = wordmark(doc);
  assert.equal(svg.tag, 'svg');
  assert.equal(svg.getAttribute('class'), 'batonly-mark');
  assert.equal(svg.getAttribute('viewBox'), '0 0 216 98');
  assert.equal(svg.getAttribute('role'), 'img');
  assert.equal(svg.getAttribute('aria-label'), 'Batonly');
  assert.equal(svg.getAttribute('focusable'), 'false');
  const nodes = svg.all();
  assert.ok(nodes.some((n) => n.getAttribute('class') === 'wm-ink'), 'the ink path is there');
  for (const n of nodes) {
    for (const [k, v] of n.attrs) {
      if (k === 'clip-path') assert.match(v, /^url\(#wm\d+-bw[clr]\)$/, v);
      else if (k === 'fill') assert.ok(!/^url\((?!#wm\d+-bwg[lr]\))/.test(v), `${k}=${v}`);
      assert.ok(!/https?:\/\//.test(v), `${k} names an address: ${v}`);
    }
  }
});

test('two mounts never share clip or gradient ids', () => {
  const { doc } = createFakeDocument();
  const ids = (svg) => svg.all().map((n) => n.getAttribute('id')).filter(Boolean);
  const first = ids(wordmark(doc));
  const second = ids(wordmark(doc));
  assert.ok(first.length > 0 && second.length > 0);
  assert.deepEqual(first.filter((id) => second.includes(id)), []);
});
