// The invite link's static chat preview (marketing, 30 Dec): exact title and text, the approved 1200x630 share
// picture from the page's own origin, and no name, task or secret part of the link.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { SHARE_PICTURE_ALT, SHARE_TITLE, SHARE_TEXT, fillShareTags, sharePagePlugin } from '../../../scripts/share.mjs';

const index = readFileSync(new URL('../../../index.html', import.meta.url), 'utf8');
const meta = (attr, key) => {
  const m = new RegExp(`<meta ${attr}="${key}" content="([^"]*)"\\s*/>`).exec(index);
  return m?.[1] ?? null;
};

test('the invite link preview has the exact title and text in Open Graph and Twitter tags', () => {
  assert.equal(SHARE_TITLE, "You're invited to use a friend's AI agent");
  assert.equal(SHARE_TEXT, 'Pick a task. Their agent does it on their computer, and the result comes back to you.');
  assert.equal(meta('property', 'og:title'), SHARE_TITLE);
  assert.equal(meta('name', 'twitter:title'), SHARE_TITLE);
  assert.equal(meta('property', 'og:description'), SHARE_TEXT);
  assert.equal(meta('name', 'twitter:description'), SHARE_TEXT);
  assert.equal(meta('name', 'description'), SHARE_TEXT);
});

test('the preview uses the approved share picture, 1200x630, from the same page origin only', () => {
  assert.equal(meta('property', 'og:image'), '__BATONLY_ORIGIN__/share-picture.png');
  assert.equal(meta('name', 'twitter:image'), '__BATONLY_ORIGIN__/share-picture.png');
  assert.equal(meta('property', 'og:image:type'), 'image/png');
  assert.equal(meta('property', 'og:image:width'), '1200');
  assert.equal(meta('property', 'og:image:height'), '630');
  assert.equal(meta('property', 'og:image:alt'), SHARE_PICTURE_ALT);
  assert.equal(meta('name', 'twitter:image:alt'), SHARE_PICTURE_ALT);
  const png = readFileSync(new URL('../../../public/share-picture.png', import.meta.url));
  assert.deepEqual([...png.subarray(0, 8)], [137, 80, 78, 71, 13, 10, 26, 10]);
  assert.equal(png.readUInt32BE(16), 1200);
  assert.equal(png.readUInt32BE(20), 630);
});

test('the Vite plugin fills only index.html with the own origin, never another page', () => {
  const plugin = sharePagePlugin('https://pair.batonly.ai');
  const out = plugin.transformIndexHtml.handler(index, { filename: '/repo/apps/friend-page/index.html' });
  assert.equal(out.includes('__BATONLY_ORIGIN__'), false);
  assert.match(out, /property="og:image" content="https:\/\/pair\.batonly\.ai\/share-picture\.png"/);
  const terms = '<html><head><title>Terms</title></head></html>';
  assert.equal(plugin.transformIndexHtml.handler(terms, { filename: '/repo/apps/friend-page/terms.html' }), terms);
});

test('the preview tags never carry a name, a task or a link secret; the origin is filled per build', () => {
  const production = fillShareTags(index, 'https://pair.batonly.ai');
  const testBuild = fillShareTags(index, 'https://batonly-friend-page-test.pages.dev');
  assert.equal(production.includes('__BATONLY_ORIGIN__'), false);
  assert.equal(testBuild.includes('__BATONLY_ORIGIN__'), false);
  assert.match(production, /property="og:url" content="https:\/\/pair\.batonly\.ai\/"/);
  assert.match(production, /property="og:image" content="https:\/\/pair\.batonly\.ai\/share-picture\.png"/);
  assert.match(testBuild, /property="og:image" content="https:\/\/batonly-friend-page-test\.pages\.dev\/share-picture\.png"/);
  for (const [, content] of index.matchAll(/<meta [^>]*content="([^"]*)"/g)) {
    assert.equal(/[?#]/.test(content), false, content);
    assert.doesNotMatch(content, /\{Name\}|Sam|Maya|secret/i, content);
  }
});
