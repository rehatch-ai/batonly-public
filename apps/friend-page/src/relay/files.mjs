// A friend's file to and from the relay's file store (C38, #1439; relay.md § Blobs, § Browsers). The relay hands out
// short-lived signed addresses (`blob.put`, `blob.get` on the connection); this file moves the sealed bytes with one
// `PUT` or one `GET`. Only sealed bytes go through here: the core (core.js `sealFile`, `openFile`) seals and opens.
//
// A signed address is a bearer credential while it lives: it is never logged, never stored, never shown. The page
// fetches one only on its own file store (deploy/targets.mjs `fileStore`, the same origin the content policy's
// `connect-src` names), so a relay cannot point the page anywhere else; redirects are not followed, and a download
// is dropped as soon as it passes the size the relay gave (which the caller checks against the reference first).
//
// X12c: a transfer has a whole-time limit and, where progress is observable (bytes sent by an XHR upload, bytes read
// from a download stream), a no-progress stall limit. Both reject with RelayError `relay.transfer_timeout` (never the
// address), abort the request (an XHR is aborted, a fetch body is cancelled) and clear their timers. Once an upload
// has sent all its bytes the stall timer is suspended, so a slow store response is bounded only by the whole-time
// limit. The fetch upload path (Node/tests) has no bytes-sent progress to watch, so only its whole-time limit applies.
// The caller's signal still wins (its reason is kept, e.g. `file.cancelled`).

import { RelayError } from "./errors.mjs";

/** The longest a transfer may take (the app's 15-minute transfer limit, relay.md § Blobs). */
export const TRANSFER_MS = 15 * 60_000;

/** How long a transfer may make no progress (bytes sent by an XHR upload, bytes read from a download stream) before
 *  it is stopped as stalled. Suspended for an upload once all bytes are sent. */
export const TRANSFER_STALL_MS = 30_000;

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

/** A promise that rejects with the transfer signal's reason as soon as it aborts, even if the underlying call ignores the signal. */
function abortable(promise, signal) {
  if (signal.aborted) return Promise.reject(signal.reason);
  return new Promise((resolve, reject) => {
    const onAbort = () => reject(signal.reason);
    signal.addEventListener("abort", onAbort, { once: true });
    promise.then(
      (v) => { signal.removeEventListener("abort", onAbort); resolve(v); },
      (e) => { signal.removeEventListener("abort", onAbort); reject(e); },
    );
  });
}

/** Drop a response body this page does not use (an upload's answer), so the connection is not left waiting on it. */
function discardBody(res) {
  try { void res.body?.cancel?.()?.catch?.(() => {}); } catch { /* no body */ }
}

/**
 * A transfer stopwatch: the whole-time limit and, when `stallMs` > 0, an idle limit reset by `touch()` on every byte.
 * The caller's signal is followed; its reason is kept. Test-only `transferMs`/`stallMs` may shorten either wait.
 */
function timed(signal, { transferMs = TRANSFER_MS, stallMs = 0 } = {}) {
  const ctl = new AbortController();
  let totalTimer = null;
  let stallTimer = null;
  let bytesDone = false;
  const clearTimers = () => {
    if (totalTimer !== null) clearTimeout(totalTimer);
    if (stallTimer !== null) clearTimeout(stallTimer);
    totalTimer = null;
    stallTimer = null;
  };
  const stop = (detail) => {
    if (ctl.signal.aborted) return;
    clearTimers();
    ctl.abort(new RelayError("relay.transfer_timeout", detail));
  };
  const touch = () => {
    if (!(stallMs > 0) || bytesDone || ctl.signal.aborted) return;
    if (stallTimer !== null) clearTimeout(stallTimer);
    stallTimer = setTimeout(() => stop("the transfer stopped moving"), stallMs);
  };
  /** All request bytes are sent: stop watching for a sending stall, and only the whole-time limit remains. */
  const bytesComplete = () => {
    bytesDone = true;
    if (stallTimer !== null) clearTimeout(stallTimer);
    stallTimer = null;
  };
  const onAbort = () => {
    clearTimers();
    if (!ctl.signal.aborted) ctl.abort(signal.reason);
  };
  if (signal?.aborted) {
    ctl.abort(signal.reason);
  } else {
    signal?.addEventListener("abort", onAbort, { once: true });
    if (transferMs > 0) totalTimer = setTimeout(() => stop("the transfer took too long"), transferMs);
    touch();
  }
  return {
    signal: ctl.signal,
    touch,
    bytesComplete,
    done() {
      clearTimers();
      signal?.removeEventListener("abort", onAbort);
    },
  };
}

/** The reason a failed transfer stopped: the caller's abort, then this transfer's own timeout/stall, else null. */
function stoppedReason(o, t, e) {
  if (o.signal?.aborted) return o.signal.reason ?? e;
  if (t.signal.aborted && t.signal.reason) return t.signal.reason;
  return null;
}

/**
 * Upload sealed bytes to the slot `blob.put` gave. Resolves when the store took them; rejects with RelayError
 * `relay.transfer` (no connection, or the store refused: `status` in the detail, never the address) or
 * `relay.transfer_timeout` (the whole-time limit, or no bytes sent within the stall limit).
 *
 * X12b: in a browser this uses XMLHttpRequest for its upload progress events (`xhr.upload.onprogress`: bytes sent,
 * never content) and its abort; the same checked slot and headers, no credentials, no redirect followed by the page's
 * content policy (`connect-src` names only the file store). The stall limit covers sending bytes and is suspended once
 * all bytes are sent (a slow store response is bounded by the whole-time limit). Node tests without XMLHttpRequest,
 * and tests that inject `fetch`, use the fetch path (progress is then 0% and 100% only, and there is no bytes-sent
 * progress to watch, so only the whole-time limit applies); its unused response body is cancelled.
 * @param {{url: string, method?: string}} slot
 * @param {Uint8Array} bytes
 * @param {{fileStore: string, fetch?: typeof fetch, xhr?: typeof XMLHttpRequest, signal?: AbortSignal,
 *   onProgress?: (loaded: number, total: number) => void, transferMs?: number, stallMs?: number}} o
 */
export async function upload(slot, bytes, o) {
  const u = storeUrl(slot.url, o.fileStore);
  if (slot.method !== undefined && slot.method !== "PUT") throw new RelayError("relay.bad_request", "not a PUT slot");
  const total = bytes.byteLength;
  const progress = typeof o.onProgress === "function" ? o.onProgress : null;
  const Xhr = o.xhr ?? (typeof globalThis.XMLHttpRequest === "function" ? globalThis.XMLHttpRequest : null);
  const t = timed(o.signal, {
    transferMs: o.transferMs ?? TRANSFER_MS,
    stallMs: Xhr ? (o.stallMs ?? TRANSFER_STALL_MS) : 0,
  });
  try {
    if (Xhr) {
      await uploadXhr(Xhr, u, bytes, t, progress, total);
    } else {
      if (progress) progress(0, total);
      let res;
      try {
        res = await abortable((o.fetch ?? fetch)(u.href, {
          method: "PUT", body: bytes, headers: { "Content-Type": "application/octet-stream" }, redirect: "error",
          credentials: "omit", cache: "no-store", referrerPolicy: "no-referrer", signal: t.signal,
        }), t.signal);
      } catch (e) {
        throw stoppedReason(o, t, e) ?? (e instanceof RelayError ? e : new RelayError("relay.transfer", "no answer from the file store"));
      }
      discardBody(res);
      if (!res.ok) throw new RelayError("relay.transfer", `the file store answered ${res.status}`);
      if (progress) progress(total, total);
    }
  } catch (e) {
    throw stoppedReason(o, t, e) ?? (e instanceof RelayError ? e : new RelayError("relay.transfer", "no answer from the file store"));
  } finally {
    t.done();
  }
}

/** The browser upload: PUT the sealed bytes, report bytes sent (clamped, never backwards), reset the stall timer, abort on stop. */
function uploadXhr(Xhr, u, bytes, t, progress, total) {
  return new Promise((resolve, reject) => {
    const signal = t.signal;
    let settled = false;
    let xhr = null;
    let lastReported = 0;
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
      const raw = Number(loaded);
      const n = Number.isFinite(raw) && raw > 0 ? Math.min(total, raw) : 0;
      if (n <= lastReported) return;
      lastReported = n;
      if (total > 0 && n >= total) t.bytesComplete();
      else t.touch();
      if (progress && !settled) progress(n, total);
    };
    if (xhr.upload) {
      xhr.upload.onprogress = (e) => {
        if (e?.lengthComputable !== false && Number.isFinite(e?.loaded)) report(e.loaded);
      };
      xhr.upload.onload = () => t.bytesComplete();
    }
    xhr.onerror = () => finish(reject, new RelayError("relay.transfer", "no answer from the file store"));
    xhr.ontimeout = () => finish(reject, new RelayError("relay.transfer_timeout", "the transfer took too long"));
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
    try {
      xhr.send(bytes);
      if (total === 0) t.bytesComplete();
    } catch { finish(reject, new RelayError("relay.transfer", "no answer from the file store")); }
  });
}

/**
 * Download the sealed bytes `blob.get` named: exactly `size` bytes, or RelayError `relay.transfer` (no connection,
 * a refusal, or another length) or `relay.transfer_timeout` (whole-time limit, or no bytes received within the stall
 * limit). The body is read as a stream, resetting the stall timer on each chunk and dropped as soon as it passes
 * `size` (a body with no stream, only in tests, is read whole and then checked).
 * @param {{url: string, size: number}} got
 * @param {{fileStore: string, fetch?: typeof fetch, signal?: AbortSignal, transferMs?: number, stallMs?: number}} o
 * @returns {Promise<Uint8Array>}
 */
export async function download(got, o) {
  const u = storeUrl(got.url, o.fileStore);
  const size = got.size;
  if (!Number.isSafeInteger(size) || size < 0) throw new RelayError("relay.bad_request", "no size");
  const t = timed(o.signal, {
    transferMs: o.transferMs ?? TRANSFER_MS,
    stallMs: o.stallMs ?? TRANSFER_STALL_MS,
  });
  try {
    let res;
    try {
      res = await abortable((o.fetch ?? fetch)(u.href, {
        method: "GET", redirect: "error", credentials: "omit", cache: "no-store", referrerPolicy: "no-referrer", signal: t.signal,
      }), t.signal);
    } catch (e) {
      throw stoppedReason(o, t, e) ?? (e instanceof RelayError ? e : new RelayError("relay.transfer", "no answer from the file store"));
    }
    if (!res.ok) {
      discardBody(res);
      throw new RelayError("relay.transfer", `the file store answered ${res.status}`);
    }
    const out = new Uint8Array(size);
    let at = 0;
    const reader = res.body?.getReader?.();
    if (!reader) {
      let all;
      try {
        t.touch();
        all = new Uint8Array(await abortable(res.arrayBuffer(), t.signal));
      } catch (e) {
        throw stoppedReason(o, t, e) ?? (e instanceof RelayError ? e : new RelayError("relay.transfer", "no answer from the file store"));
      }
      if (all.byteLength !== size) throw new RelayError("relay.transfer", "another length");
      return all;
    }
    try {
      for (;;) {
        let step;
        try {
          step = await abortable(reader.read(), t.signal);
        } catch (e) {
          throw stoppedReason(o, t, e) ?? (e instanceof RelayError ? e : new RelayError("relay.transfer", "no answer from the file store"));
        }
        const { done, value } = step;
        if (done) break;
        t.touch();
        if (at + value.byteLength > size) {
          throw new RelayError("relay.transfer", "longer than the relay said");
        }
        out.set(value, at);
        at += value.byteLength;
      }
    } catch (e) {
      try { void reader.cancel()?.catch?.(() => {}); } catch { /* already stopped */ }
      throw e;
    }
    if (at !== size) throw new RelayError("relay.transfer", "shorter than the relay said");
    return out;
  } finally {
    t.done();
  }
}
