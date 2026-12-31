// A friend's file to and from the relay's file store (C38): only the page's own store, the exact size, no redirect.
//   node --test "apps/friend-page/src/relay/test/*.test.mjs"
import { test } from "node:test";
import assert from "node:assert/strict";
import { download, storeUrl, upload } from "../files.mjs";

const STORE = "https://files.example";
const delay = (ms) => new Promise((r) => setTimeout(r, ms));

test("only an address on the page's own file store is fetched", () => {
  assert.equal(storeUrl("https://files.example/v1/blobs/b?sig=1", STORE).pathname, "/v1/blobs/b");
  for (const bad of [
    "https://other.example/v1/blobs/b", "http://files.example/v1/blobs/b", "https://files.example:444/x",
    "https://user:pw@files.example/x", "javascript:alert(1)", "not an address",
  ]) {
    assert.throws(() => storeUrl(bad, STORE), (e) => e.code === "relay.bad_url", bad);
  }
});

test("upload: one PUT of the sealed bytes, no credentials, no redirect; a refusal or no answer is relay.transfer", async () => {
  const seen = [];
  const fetch = async (url, init) => { seen.push({ url, ...init }); return new Response(null, { status: 200 }); };
  const bytes = new Uint8Array(56);
  await upload({ url: `${STORE}/u`, method: "PUT" }, bytes, { fileStore: STORE, fetch });
  assert.deepEqual([seen[0].url, seen[0].method, seen[0].body, seen[0].redirect, seen[0].credentials], [`${STORE}/u`, "PUT", bytes, "error", "omit"]);
  await assert.rejects(upload({ url: `${STORE}/u` }, bytes, { fileStore: STORE, fetch: async () => new Response(null, { status: 403 }) }), (e) => e.code === "relay.transfer" && !e.message.includes(STORE));
  await assert.rejects(upload({ url: `${STORE}/u` }, bytes, { fileStore: STORE, fetch: async () => { throw new TypeError("offline"); } }), (e) => e.code === "relay.transfer");
  await assert.rejects(upload({ url: `${STORE}/u`, method: "POST" }, bytes, { fileStore: STORE, fetch }), (e) => e.code === "relay.bad_request");
  await assert.rejects(upload({ url: "https://evil.example/u" }, bytes, { fileStore: STORE, fetch }), (e) => e.code === "relay.bad_url");
  assert.equal(seen.length, 1);
});

test("download: exactly the size the relay gave; longer or shorter is relay.transfer", async () => {
  const body = (n) => async () => new Response(new Uint8Array(n).fill(7), { status: 200 });
  const got = await download({ url: `${STORE}/d`, size: 60 }, { fileStore: STORE, fetch: body(60) });
  assert.equal(got.byteLength, 60);
  assert.equal(got[59], 7);
  await assert.rejects(download({ url: `${STORE}/d`, size: 60 }, { fileStore: STORE, fetch: body(61) }), (e) => e.code === "relay.transfer");
  await assert.rejects(download({ url: `${STORE}/d`, size: 60 }, { fileStore: STORE, fetch: body(59) }), (e) => e.code === "relay.transfer");
  await assert.rejects(download({ url: `${STORE}/d`, size: 60 }, { fileStore: STORE, fetch: async () => new Response(null, { status: 404 }) }), (e) => e.code === "relay.transfer");
  await assert.rejects(download({ url: `${STORE}/d` }, { fileStore: STORE, fetch: body(1) }), (e) => e.code === "relay.bad_request");
});

// ---------------------------------------------------------------- X12b: upload progress and cancel (XHR)

function fakeXhr({ auto = true, status = 200, responseURL = `${STORE}/u` } = {}) {
  const instances = [];
  class FakeXhr {
    constructor() {
      this.upload = {};
      this.status = 0;
      this.headers = {};
      this.aborted = false;
      this.responseURL = responseURL;
      instances.push(this);
    }
    open(method, url, async) { this.method = method; this.url = url; this.async = async; }
    setRequestHeader(k, v) { this.headers[k] = v; }
    send(body) {
      this.body = body;
      if (auto) this.respond(status);
    }
    abort() {
      if (this.aborted) return;
      this.aborted = true;
      this.onabort?.();
    }
    progress(loaded, total, lengthComputable = true) { this.upload.onprogress?.({ loaded, total, lengthComputable }); }
    respond(code = 200) { this.status = code; this.responseURL = responseURL; this.onload?.(); }
    fail() { this.onerror?.(); }
  }
  return { XHR: FakeXhr, instances };
}

test('upload progress (XHR): one PUT to the checked store, no credentials, bytes sent only, 0..100%', async () => {
  const f = fakeXhr({ auto: false });
  const bytes = new Uint8Array(56).fill(3);
  const seen = [];
  const p = upload({ url: `${STORE}/u`, method: 'PUT' }, bytes, { fileStore: STORE, xhr: f.XHR, onProgress: (n, t) => seen.push([n, t]) });
  const xhr = f.instances[0];
  assert.deepEqual([xhr.method, xhr.url, xhr.async, xhr.withCredentials, xhr.headers['Content-Type']], ['PUT', `${STORE}/u`, true, false, 'application/octet-stream']);
  assert.equal(xhr.body, bytes);
  xhr.progress(28, 56);
  xhr.progress(70, 56); // clamped to the total
  xhr.progress(56, 56, false); // not computable: ignored
  xhr.respond(200);
  await p;
  assert.deepEqual(seen, [[28, 56], [56, 56]]);
});

test('upload progress (XHR) edges: clamped to total, never backwards or negative, zero ignored', async () => {
  const f = fakeXhr({ auto: false });
  const seen = [];
  const p = upload({ url: `${STORE}/u`, method: 'PUT' }, new Uint8Array(56), {
    fileStore: STORE, xhr: f.XHR, stallMs: 0, onProgress: (n, t) => seen.push([n, t]),
  });
  const xhr = f.instances[0];
  xhr.progress(0, 56); // already the initial state: ignored
  xhr.progress(-10, 56); // negative: ignored
  xhr.progress(NaN, 56); // not a number: ignored
  xhr.progress(28, 56);
  xhr.progress(20, 56); // backwards: ignored
  xhr.progress(70, 56); // clamped to total
  xhr.progress(56, 56);
  xhr.respond(200);
  await p;
  assert.deepEqual(seen, [[28, 56], [56, 56]]);
});

test('upload (XHR): a refusal, a network error or another answer address is relay.transfer, never the address', async () => {
  const bytes = new Uint8Array(8);
  const refused = fakeXhr({ auto: false, status: 403 });
  const p1 = upload({ url: `${STORE}/u` }, bytes, { fileStore: STORE, xhr: refused.XHR });
  refused.instances[0].respond(403);
  await assert.rejects(p1, (e) => e.code === 'relay.transfer' && /403/.test(e.detail) && !e.message.includes(STORE));
  const offline = fakeXhr({ auto: false });
  const p2 = upload({ url: `${STORE}/u` }, bytes, { fileStore: STORE, xhr: offline.XHR });
  offline.instances[0].fail();
  await assert.rejects(p2, (e) => e.code === 'relay.transfer');
  const other = fakeXhr({ auto: true, responseURL: 'https://elsewhere.example/u' });
  await assert.rejects(upload({ url: `${STORE}/u` }, bytes, { fileStore: STORE, xhr: other.XHR }), (e) => e.code === 'relay.transfer' && /another address/.test(e.detail));
});


test('upload (XHR): the whole-time limit or a stall rejects relay.transfer_timeout, aborts, and names no address', async () => {
  const bytes = new Uint8Array(56);
  const total = fakeXhr({ auto: false });
  const p1 = upload({ url: `${STORE}/u` }, bytes, { fileStore: STORE, xhr: total.XHR, transferMs: 20, stallMs: 0 });
  await assert.rejects(p1, (e) => e.code === 'relay.transfer_timeout' && /took too long/.test(e.detail) && !e.message.includes(STORE));
  assert.equal(total.instances[0].aborted, true);

  const stall = fakeXhr({ auto: false });
  const p2 = upload({ url: `${STORE}/u` }, bytes, { fileStore: STORE, xhr: stall.XHR, transferMs: 500, stallMs: 20 });
  stall.instances[0].progress(10, 56);
  await assert.rejects(p2, (e) => e.code === 'relay.transfer_timeout' && /stopped moving/.test(e.detail) && !e.message.includes(STORE));
  assert.equal(stall.instances[0].aborted, true);

  // The fetch path (no progress events) still has the whole-time limit, even if the fetch ignores its signal.
  const hanging = () => new Promise(() => {});
  await assert.rejects(
    upload({ url: `${STORE}/u` }, bytes, { fileStore: STORE, fetch: hanging, transferMs: 20 }),
    (e) => e.code === 'relay.transfer_timeout' && /took too long/.test(e.detail),
  );
});

test('upload (XHR): bytes sent reset the stall limit', async () => {
  const f = fakeXhr({ auto: false });
  const seen = [];
  const p = upload({ url: `${STORE}/u` }, new Uint8Array(56), {
    fileStore: STORE, xhr: f.XHR, stallMs: 120, transferMs: 1000, onProgress: (n, t) => seen.push([n, t]),
  });
  const xhr = f.instances[0];
  await delay(50);
  xhr.progress(10, 56);
  await delay(50);
  xhr.progress(20, 56);
  await delay(50); // 150 ms in all: past the 120 ms stall, but each gap was under it
  xhr.respond(200);
  await p;
  assert.deepEqual(seen, [[10, 56], [20, 56], [56, 56]]);
});

test('upload cancel (XHR): the transfer signal aborts the request and keeps the reason code', async () => {
  const f = fakeXhr({ auto: false });
  const ctl = new AbortController();
  const seen = [];
  const reason = Object.assign(new Error('cancelled'), { code: 'file.cancelled' });
  const p = upload({ url: `${STORE}/u` }, new Uint8Array(56), { fileStore: STORE, xhr: f.XHR, signal: ctl.signal, onProgress: (n) => seen.push(n) });
  const xhr = f.instances[0];
  xhr.progress(10, 56);
  ctl.abort(reason);
  await assert.rejects(p, (e) => e === reason && e.code === 'file.cancelled');
  assert.equal(xhr.aborted, true);
  xhr.progress(40, 56);
  assert.deepEqual(seen, [10], 'no progress after cancel');
});

test('upload (XHR) with fetch injected too still uses XHR, and a bad slot is refused before any request', async () => {
  const f = fakeXhr({ auto: true });
  const fetch = async () => { throw new Error('fetch must not be used when XHR is given'); };
  await upload({ url: `${STORE}/u` }, new Uint8Array(3), { fileStore: STORE, xhr: f.XHR, fetch });
  assert.equal(f.instances.length, 1);
  const noXhr = fakeXhr();
  await assert.rejects(upload({ url: 'https://other.example/u' }, new Uint8Array(3), { fileStore: STORE, xhr: noXhr.XHR }), (e) => e.code === 'relay.bad_url');
  assert.equal(noXhr.instances.length, 0);
});

test('download: the whole-time limit and a stalled stream reject relay.transfer_timeout and cancel the body', async () => {
  const hanging = () => new Promise(() => {});
  await assert.rejects(
    download({ url: `${STORE}/d`, size: 60 }, { fileStore: STORE, fetch: hanging, transferMs: 20 }),
    (e) => e.code === "relay.transfer_timeout" && /took too long/.test(e.detail) && !e.message.includes(STORE),
  );

  let cancelled = false;
  const stream = new ReadableStream({
    start(c) { c.enqueue(new Uint8Array(30)); },
    cancel() { cancelled = true; },
  });
  await assert.rejects(
    download({ url: `${STORE}/d`, size: 60 }, { fileStore: STORE, fetch: async () => new Response(stream, { status: 200 }), transferMs: 500, stallMs: 20 }),
    (e) => e.code === "relay.transfer_timeout" && /stopped moving/.test(e.detail),
  );
  await delay(5);
  assert.equal(cancelled, true, "the stalled body is dropped");

  // Bytes received reset the stall limit: 150 ms in all with a 120 ms stall, each chunk 50 ms apart.
  const chunks = [new Uint8Array(20), new Uint8Array(20), new Uint8Array(20)];
  const slow = new ReadableStream({
    async start(c) {
      for (const chunk of chunks) { await delay(50); c.enqueue(chunk); }
      c.close();
    },
  });
  const got = await download({ url: `${STORE}/d`, size: 60 }, {
    fileStore: STORE, fetch: async () => new Response(slow, { status: 200 }), transferMs: 1000, stallMs: 120,
  });
  assert.equal(got.byteLength, 60);
  assert.equal(got[59], 0);
});

test('download: abort by the caller keeps the caller\'s reason, not a timeout', async () => {
  const ctl = new AbortController();
  const reason = Object.assign(new Error('cancelled'), { code: 'file.cancelled' });
  const p = download({ url: `${STORE}/d`, size: 60 }, { fileStore: STORE, fetch: () => new Promise(() => {}), signal: ctl.signal });
  ctl.abort(reason);
  await assert.rejects(p, (e) => e === reason && e.code === 'file.cancelled');
});
