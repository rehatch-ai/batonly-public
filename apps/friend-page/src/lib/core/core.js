// The protocol core in the friend's page (#1431, C30): batonly-core built for
// WebAssembly (apps/friend-page/core-wasm), and the calls the page makes on
// it. Plain JavaScript with types in core.d.ts, so it runs in a browser and
// in Node as it is.
//
// The device key (Ed25519) is a WebCrypto key the page cannot export (N8). It
// never enters the core: sealing and the encryption key statement are split,
// the core hands back the exact bytes to sign, WebCrypto signs them, and the
// core checks the signature before it attaches it (sealWith, newKeyWith).
// The encryption key (X25519) lives inside the core; it comes out only as
// `stored`, the exported key ring, for the page to keep in IndexedDB and give
// back with `ring_load` after a reload.
//
// Opening: the receiver state (seen envelopes and `seq`) is the page's to
// keep. Pass the newest state to every `open`, run one `open` at a time
// across tabs (a Web Lock), and store the returned state before acting on the
// payload; otherwise a replayed envelope can be accepted twice.
//
// A friend's file (#1469, C68): sealFile checks the file's size before it
// reads it, and the core checks it again with its name and content before it
// seals it. The file's content key stays inside the core: the page uploads
// the ciphertext and puts {batonly_file: handle, blob_id, expires_at} where
// the file's part goes in the payload it passes to sealWith. A file that
// comes back is named by a handle in what `open` returns (`batonly_file`);
// openFile checks it whole before it gives any of it back. After a reload
// (or file_forget), call("file_reopen", {device_id, envelope, paired, now})
// on the stored envelope gives the file parts with new handles, without the
// replay check and without committing anything.
//
// If the core ever stops on an internal error (a Rust panic aborts in wasm),
// every later call throws CoreError "core.stopped": load a new core and give
// it the stored ring again.

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true });

/** A refusal from the core, or from this wrapper. `code` is stable. */
export class CoreError extends Error {
  constructor(code, detail, extra = {}) {
    super(`${code}: ${detail}`);
    this.name = "CoreError";
    this.code = code;
    this.detail = detail;
    this.extra = extra;
  }
}

export function toB64u(bytes) {
  const u8 = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  let s = "";
  for (let i = 0; i < u8.length; i += 0x8000) {
    s += String.fromCharCode(...u8.subarray(i, i + 0x8000));
  }
  return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function fromB64u(text) {
  const b = atob(text.replace(/-/g, "+").replace(/_/g, "/"));
  const out = new Uint8Array(b.length);
  for (let i = 0; i < b.length; i++) out[i] = b.charCodeAt(i);
  return out;
}

/**
 * Load the core. `source` is the wasm file's bytes, a compiled
 * WebAssembly.Module, or a fetch Response (or a promise of one).
 */
export async function loadCore(source) {
  let memory = null;
  const imports = {
    env: {
      // getrandom's backend (core-wasm/src/abi.rs): 0 on success.
      bc_random(ptr, len) {
        try {
          crypto.getRandomValues(new Uint8Array(memory.buffer, ptr, len));
          return 0;
        } catch {
          return 1;
        }
      },
    },
  };
  let instance;
  const resolved = await source;
  if (resolved instanceof WebAssembly.Module) {
    instance = await WebAssembly.instantiate(resolved, imports);
  } else if (typeof Response !== "undefined" && resolved instanceof Response) {
    // Compiles while it downloads; needs Content-Type application/wasm.
    ({ instance } = await WebAssembly.instantiateStreaming(resolved, imports));
  } else {
    ({ instance } = await WebAssembly.instantiate(resolved, imports));
  }
  const ex = instance.exports;
  memory = ex.memory;
  return new Core(ex);
}

class Core {
  #ex;
  #stopped = false;
  #keyBusy = false;

  constructor(exports) {
    this.#ex = exports;
  }

  /** Run one op. Returns its `out`; throws CoreError on a refusal. */
  call(op, args = {}) {
    if (this.#stopped) {
      throw new CoreError("core.stopped", "the core stopped on an internal error; load it again");
    }
    const req = encoder.encode(JSON.stringify({ ...args, op }));
    let text;
    try {
      const ptr = this.#ex.bc_in(req.length);
      new Uint8Array(this.#ex.memory.buffer, ptr, req.length).set(req);
      req.fill(0);
      this.#ex.bc_call();
      const out = new Uint8Array(this.#ex.memory.buffer, this.#ex.bc_out_ptr(), this.#ex.bc_out_len());
      text = decoder.decode(out);
      this.#ex.bc_out_clear();
    } catch (e) {
      this.#stopped = true;
      throw new CoreError("core.stopped", `the core stopped: ${e && e.message}`);
    }
    const answer = JSON.parse(text);
    if (answer.ok) return answer.out;
    const { code, detail, ...extra } = answer.error;
    throw new CoreError(code, detail, extra);
  }

  /**
   * Seal a payload and sign it with the device key (a WebCrypto Ed25519
   * private key, which may be non-extractable). Returns the envelope's JSON
   * text. Args: {from, to, recipient_enc_pk, ts, ttl, payload}.
   */
  async sealWith(deviceKey, args) {
    const { id, signing_input } = this.call("seal", args);
    const sig = await sign(deviceKey, signing_input);
    return this.call("seal_finish", { id, sig }).envelope;
  }

  /**
   * Check and seal a friend's file (a File, or {name, bytes}) for the
   * owner's computer. Any type is opaque bytes; zero bytes is allowed.
   * Returns {handle, ciphertext (Uint8Array), size, media_type}: upload the
   * ciphertext, then name the handle in sealWith. Throws CoreError
   * file.too_large or file.name before anything is sealed.
   */
  async sealFile(file) {
    const max = this.call("info").friend_file_max_bytes;
    // A File (a Blob, perhaps from another frame; Blob has a bytes() method
    // of its own), or {name, bytes} with an ArrayBuffer or a typed array.
    const isBlob = typeof file.arrayBuffer === "function" && typeof file.size === "number";
    if (!isBlob && !(file.bytes instanceof ArrayBuffer || ArrayBuffer.isView(file.bytes))) {
      throw new CoreError("request.invalid", "a File, or {name, bytes} with bytes an ArrayBuffer or typed array");
    }
    const size = isBlob ? file.size : file.bytes.byteLength;
    // Before the file is read: a large file is never loaded.
    if (size > max) throw new CoreError("file.too_large", "the file is over the size limit");
    const raw = isBlob ? await file.arrayBuffer() : file.bytes;
    const bytes = ArrayBuffer.isView(raw) ? new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength) : new Uint8Array(raw);
    const data = toB64u(bytes);
    if (isBlob) bytes.fill(0);
    const out = this.call("file_seal", { name: file.name, data });
    return { ...out, ciphertext: fromB64u(out.ciphertext) };
  }

  /**
   * Open a file that came back, by the handle `open` gave
   * (`batonly_file`), with its downloaded ciphertext. Every chunk, the size
   * and the SHA-256 are checked first. Returns {name, media_type, size,
   * bytes, text}: `text` is the file as a string when it is a text kind
   * and UTF-8, otherwise null; show it only as text.
   */
  openFile(handle, ciphertext) {
    const out = this.call("file_open", { handle, ciphertext: toB64u(ciphertext) });
    const bytes = fromB64u(out.data);
    return {
      name: out.name,
      media_type: out.media_type,
      size: out.size,
      bytes,
      text: out.is_text ? decoder.decode(bytes) : null,
    };
  }

  /**
   * A new encryption key (the first, or the 30-day change), its statement
   * signed by the device key. Returns {statement, stored}: send the
   * statement, keep `stored` in IndexedDB.
   */
  async newKeyWith(deviceKey, { device_id, now }) {
    // One new key at a time: the core holds one waiting key.
    if (this.#keyBusy) throw new CoreError("key.busy", "a new key is already being made");
    this.#keyBusy = true;
    try {
      const { signing_input } = this.call("key_new", { device_id, now });
      return this.call("key_finish", { sig: await sign(deviceKey, signing_input) });
    } finally {
      this.#keyBusy = false;
    }
  }
}

async function sign(deviceKey, signingInput) {
  const sig = await crypto.subtle.sign("Ed25519", deviceKey, fromB64u(signingInput));
  return toB64u(sig);
}
