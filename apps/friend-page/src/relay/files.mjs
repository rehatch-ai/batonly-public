// A friend's file to and from the relay's file store (C38, #1439; relay.md § Blobs, § Browsers). The relay hands out
// short-lived signed addresses (`blob.put`, `blob.get` on the connection); this file moves the sealed bytes with one
// `PUT` or one `GET`. Only sealed bytes go through here: the core (core.js `sealFile`, `openFile`) seals and opens.
//
// A signed address is a bearer credential while it lives: it is never logged, never stored, never shown. The page
// fetches one only on its own file store (deploy/targets.mjs `fileStore`, the same origin the content policy's
// `connect-src` names), so a relay cannot point the page anywhere else; redirects are not followed, and a download
// is dropped as soon as it passes the size the relay gave (which the caller checks against the reference first).

import { RelayError } from "./errors.mjs";

/** The longest a transfer may take (the app's 15-minute transfer limit, relay.md § Blobs). */
export const TRANSFER_MS = 15 * 60_000;

/**
 * The address, when it is on the page's own file store; otherwise throws RelayError `relay.bad_url`.
 * @param {string} url the relay's signed address
 * @param {string} fileStore the build's file store origin (`https://host[:port]`)
 * @returns {URL}
 */
export function storeUrl(url, fileStore) {
  let u;
  let store;
  try {
    u = new URL(String(url));
    store = new URL(String(fileStore));
  } catch {
    throw new RelayError("relay.bad_url", "not an address");
  }
  if (u.username || u.password || u.origin !== store.origin) {
    throw new RelayError("relay.bad_url", "not the page's file store");
  }
  return u;
}

function timed(signal) {
  const ctl = new AbortController();
  if (signal?.aborted) ctl.abort(signal.reason);
  const timer = setTimeout(() => ctl.abort(new RelayError("relay.transfer", "the transfer took too long")), TRANSFER_MS);
  const onAbort = () => ctl.abort(signal.reason);
  signal?.addEventListener("abort", onAbort, { once: true });
  return { signal: ctl.signal, done: () => { clearTimeout(timer); signal?.removeEventListener("abort", onAbort); } };
}

/**
 * Upload sealed bytes to the slot `blob.put` gave. Resolves when the store took them; rejects with RelayError
 * `relay.transfer` (no connection, or the store refused: `status` in the detail, never the address).
 *
 * X12b: in a browser this uses XMLHttpRequest for its upload progress events (`xhr.upload.onprogress`: bytes sent,
 * never content) and its abort; the same checked slot and headers, no credentials, no redirect followed by the page's
 * content policy (`connect-src` names only the file store). Node tests without XMLHttpRequest, and tests that inject
 * `fetch`, use the fetch path (progress is then 0% and 100% only).
 * @param {{url: string, method?: string}} slot
 * @param {Uint8Array} bytes
 * @param {{fileStore: string, fetch?: typeof fetch, xhr?: typeof XMLHttpRequest, signal?: AbortSignal,
 *   onProgress?: (loaded: number, total: number) => void}} o
 */
export async function upload(slot, bytes, o) {
  const u = storeUrl(slot.url, o.fileStore);
  if (slot.method !== undefined && slot.method !== "PUT") throw new RelayError("relay.bad_request", "not a PUT slot");
  const total = bytes.byteLength;
  const progress = typeof o.onProgress === "function" ? o.onProgress : null;
  const t = timed(o.signal);
  try {
    const Xhr = o.xhr ?? (typeof globalThis.XMLHttpRequest === "function" ? globalThis.XMLHttpRequest : null);
    if (Xhr) {
      await uploadXhr(Xhr, u, bytes, t.signal, progress, total);
    } else {
      progress?.(0, total);
      let res;
      try {
        res = await (o.fetch ?? fetch)(u.href, {
          method: "PUT", body: bytes, headers: { "Content-Type": "application/octet-stream" }, redirect: "error",
          credentials: "omit", cache: "no-store", referrerPolicy: "no-referrer", signal: t.signal,
        });
      } catch (e) {
        if (o.signal?.aborted) throw o.signal.reason ?? e;
        if (t.signal.aborted && t.signal.reason) throw t.signal.reason;
        if (e instanceof RelayError) throw e;
        throw new RelayError("relay.transfer", "no answer from the file store");
      }
      if (!res.ok) throw new RelayError("relay.transfer", `the file store answered ${res.status}`);
      progress?.(total, total);
    }
  } catch (e) {
    if (o.signal?.aborted) throw o.signal.reason ?? e;
    if (t.signal.aborted && t.signal.reason) throw t.signal.reason;
    if (e instanceof RelayError) throw e;
    throw new RelayError("relay.transfer", "no answer from the file store");
  } finally {
    t.done();
  }
}

/** The browser upload: PUT the sealed bytes, report bytes sent, abort on the transfer signal. */
function uploadXhr(Xhr, u, bytes, signal, progress, total) {
  return new Promise((resolve, reject) => {
    let settled = false;
    let xhr;
    const finish = (fn, value) => {
      if (settled) return;
      settled = true;
      signal.removeEventListener("abort", onAbort);
      fn(value);
    };
    const onAbort = () => {
      try { xhr?.abort(); } catch { /* already stopped */ }
      finish(reject, signal.reason ?? new RelayError("relay.transfer", "the transfer was stopped"));
    };
    try {
      xhr = new Xhr();
      xhr.open("PUT", u.href, true);
      xhr.withCredentials = false;
      if (typeof xhr.setRequestHeader === "function") xhr.setRequestHeader("Content-Type", "application/octet-stream");
    } catch {
      finish(reject, new RelayError("relay.transfer", "no answer from the file store"));
      return;
    }
    const report = (loaded) => {
      if (!progress || settled) return;
      const n = Number.isFinite(loaded) && loaded > 0 ? Math.min(total, loaded) : 0;
      progress(n, total);
    };
    if (xhr.upload) {
      xhr.upload.onprogress = (e) => {
        if (e?.lengthComputable !== false && Number.isFinite(e?.loaded)) report(e.loaded);
      };
    }
    xhr.onerror = () => finish(reject, new RelayError("relay.transfer", "no answer from the file store"));
    xhr.ontimeout = () => finish(reject, new RelayError("relay.transfer", "the transfer took too long"));
    xhr.onabort = () => finish(reject, signal.reason ?? new RelayError("relay.transfer", "the transfer was stopped"));
    xhr.onload = () => {
      const status = Number(xhr.status) || 0;
      if (status >= 200 && status < 300) {
        if (xhr.responseURL) {
          try {
            if (new URL(xhr.responseURL).origin !== u.origin) {
              finish(reject, new RelayError("relay.transfer", "the file store answered from another address"));
              return;
            }
          } catch { /* no address to compare */ }
        }
        report(total);
        finish(resolve);
      } else {
        finish(reject, new RelayError("relay.transfer", `the file store answered ${status}`));
      }
    };
    if (signal.aborted) { onAbort(); return; }
    signal.addEventListener("abort", onAbort, { once: true });
    try { xhr.send(bytes); } catch { finish(reject, new RelayError("relay.transfer", "no answer from the file store")); }
  });
}

/**
 * Download the sealed bytes `blob.get` named: exactly `size` bytes, or RelayError `relay.transfer` (no connection,
 * a refusal, or another length). The body is read as a stream and dropped as soon as it passes `size` (a body with no
 * stream, only in tests, is read whole and then checked).
 * @param {{url: string, size: number}} got
 * @param {{fileStore: string, fetch?: typeof fetch, signal?: AbortSignal}} o
 * @returns {Promise<Uint8Array>}
 */
export async function download(got, o) {
  const u = storeUrl(got.url, o.fileStore);
  const size = got.size;
  if (!Number.isSafeInteger(size) || size < 0) throw new RelayError("relay.bad_request", "no size");
  const t = timed(o.signal);
  try {
    let res;
    try {
      res = await (o.fetch ?? fetch)(u.href, {
        method: "GET", redirect: "error", credentials: "omit", cache: "no-store", referrerPolicy: "no-referrer", signal: t.signal,
      });
    } catch (e) {
      if (e?.name === "AbortError" && o.signal?.aborted) throw e;
      throw new RelayError("relay.transfer", "no answer from the file store");
    }
    if (!res.ok) throw new RelayError("relay.transfer", `the file store answered ${res.status}`);
    const out = new Uint8Array(size);
    let at = 0;
    const reader = res.body?.getReader?.();
    if (!reader) {
      const all = new Uint8Array(await res.arrayBuffer());
      if (all.byteLength !== size) throw new RelayError("relay.transfer", "another length");
      return all;
    }
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      if (at + value.byteLength > size) {
        reader.cancel().catch(() => {});
        throw new RelayError("relay.transfer", "longer than the relay said");
      }
      out.set(value, at);
      at += value.byteLength;
    }
    if (at !== size) throw new RelayError("relay.transfer", "shorter than the relay said");
    return out;
  } finally {
    t.done();
  }
}
