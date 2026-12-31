// The checks of the protocol core in a browser (#1431, C30). The same module
// runs in each browser (index.html, driven by run.mjs) and in Node
// (node-check.mjs). `run(load)` returns [{name, ok, note?}].
//
// load(name) gives a file's bytes: "test" (the test build), "ship" (the
// shipped build), "expect" (tests/refusals.expect.json).

import { loadCore, CoreError, toB64u, fromB64u } from "../../src/lib/core/core.js";

// PKCS#8 for an Ed25519 seed (RFC 8410): this prefix, then the 32 bytes.
const PKCS8_ED25519 = fromB64u("MC4CAQAwBQYDK2VwBCIEIA");

async function importSeed(seedB64u) {
  const der = new Uint8Array(PKCS8_ED25519.length + 32);
  der.set(PKCS8_ED25519);
  der.set(fromB64u(seedB64u), PKCS8_ED25519.length);
  return crypto.subtle.importKey("pkcs8", der, { name: "Ed25519" }, false, ["sign"]);
}

async function newDeviceKey() {
  const pair = await crypto.subtle.generateKey({ name: "Ed25519" }, false, ["sign", "verify"]);
  const id = toB64u(await crypto.subtle.exportKey("raw", pair.publicKey));
  return { key: pair.privateKey, id };
}

function codeOf(fn) {
  try {
    fn();
    return "ok";
  } catch (e) {
    return e instanceof CoreError ? e.code : `threw ${e}`;
  }
}

async function codeOfAsync(fn) {
  try {
    await fn();
    return "ok";
  } catch (e) {
    return e instanceof CoreError ? e.code : `threw ${e}`;
  }
}

function sameJson(a, b) {
  const canon = (v) =>
    Array.isArray(v)
      ? v.map(canon)
      : v && typeof v === "object"
        ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])]))
        : v;
  return JSON.stringify(canon(a)) === JSON.stringify(canon(b));
}

export async function run(load) {
  const results = [];
  const check = (name, ok, note) => results.push(note ? { name, ok: !!ok, note } : { name, ok: !!ok });
  const step = async (name, fn) => {
    try {
      await fn();
    } catch (e) {
      check(`${name}: ${e && e.message}`, false);
    }
  };

  const core = await loadCore(load("test"));
  const expect = JSON.parse(new TextDecoder().decode(await load("expect")));

  await step("info", async () => {
    check("test build: has the test ops", core.call("info").test_ops === true);
  });

  // 1. Every repo vector, inside the core (envelope, pairing, blob, JCS,
  //    statement).
  await step("vectors", async () => {
    for (const c of core.call("vectors")) check(`vector ${c.name}`, c.ok);
  });

  const vi = core.call("vector_inputs");
  const h = vi.envelope.h;

  // 2. The device key: WebCrypto, non-extractable.
  await step("device key", async () => {
    const { key } = await newDeviceKey();
    check("device key: not extractable", key.extractable === false);
    for (const fmt of ["pkcs8", "jwk", "raw"]) {
      check(
        `device key: export as ${fmt} refused`,
        await crypto.subtle.exportKey(fmt, key).then(() => false, () => true),
      );
    }
  });

  // 3. The envelope vector through the split seal: the core seals, a
  //    non-extractable WebCrypto copy of the vector's sender key signs, the
  //    core attaches.
  await step("split seal", async () => {
    const sender = await importSeed(vi.sender_seed);
    const { id, signing_input } = core.call("test_seal_fixed", {
      from: vi.from,
      to: vi.to,
      recipient_enc_pk: vi.recipient_enc_pk,
      id: h.id,
      ts: h.ts,
      ttl: h.ttl,
      plaintext: vi.plaintext,
      esk: vi.esk,
      nonce: vi.nonce,
    });
    const sig = toB64u(await crypto.subtle.sign("Ed25519", sender, fromB64u(signing_input)));
    const env = JSON.parse(core.call("seal_finish", { id, sig }).envelope);
    check("split seal: header and ciphertext byte for byte", sameJson(env.h, vi.envelope.h) && env.ct === vi.envelope.ct);
    if (env.sig === vi.envelope.sig) {
      check("split seal: signature byte for byte", true);
    } else {
      // Safari's Ed25519 signatures are randomised (C1); the attach step has
      // already verified this one strictly.
      check("split seal: signature verifies (randomised by this browser)", core.call("verify", {
        device_id: vi.from, ctx: "batonly-envelope-v1",
        msg: toB64u(fromB64u(signing_input).subarray("batonly-envelope-v1\n".length)), sig: env.sig,
      }), "signature differs from the vector's");
    }
    // Another key's signature is refused before anything is sent.
    const other = await newDeviceKey();
    const again = core.call("test_seal_fixed", {
      from: vi.from, to: vi.to, recipient_enc_pk: vi.recipient_enc_pk, id: h.id, ts: h.ts, ttl: h.ttl,
      plaintext: vi.plaintext, esk: vi.esk, nonce: vi.nonce,
    });
    const wrong = toB64u(await crypto.subtle.sign("Ed25519", other.key, fromB64u(again.signing_input)));
    check("split seal: another key's signature refused", codeOf(() => core.call("seal_finish", { id: again.id, sig: wrong })) === "seal.bad_signature");
  });

  // 4. Device A's ring with the vector's recipient key, its statement signed
  //    by a non-extractable WebCrypto copy of device A's key (the outside
  //    signer); then the vector envelope opens with the core's own open.
  await step("outside signer and open", async () => {
    const a = await importSeed(vi.device_a_seed);
    const begun = core.call("test_key_from_secret", {
      device_id: vi.device_a, secret: vi.recipient_sk, now: h.ts - 60_000,
    });
    const sig = toB64u(await crypto.subtle.sign("Ed25519", a, fromB64u(begun.signing_input)));
    const { statement, stored } = core.call("key_finish", { sig });
    check("outside signer: the statement verifies", sameJson(core.call("statement_verify", { statement, device_id: vi.device_a }), statement));
    check("outside signer: the key is the vector's", statement.kid === vi.statement.kid && statement.enc_pk === vi.statement.enc_pk);
    check("outside signer: stored ring loads again", sameJson(core.call("ring_load", { device_id: vi.device_a, stored }).statement, statement));
    const opened = core.call("open", {
      device_id: vi.device_a, envelope: vi.envelope_text, paired: [vi.from], state: null, now: h.ts,
    });
    check("open: the vector envelope opens", sameJson(opened.payload, vi.payload));
    check("statement: the example verifies", sameJson(core.call("statement_verify", { statement: vi.statement, device_id: vi.device_a }), vi.statement));
  });

  // 5. Refusals: the same codes as the app's (tests/refusals.expect.json,
  //    which the native test checks against batonly-core's envelope::open).
  await step("refusals", async () => {
    const cases = core.call("refusal_cases");
    check("refusals: every case has a code", cases.length === Object.keys(expect.codes).length);
    for (const c of cases) {
      const { name, replay, ...req } = c;
      let got;
      if (replay) {
        const first = core.call("open", req);
        got = codeOf(() => core.call("open", { ...req, state: first.state }));
      } else {
        got = codeOf(() => core.call("open", req));
      }
      check(`refusal: ${name} -> ${expect.codes[name]}`, got === expect.codes[name], got === expect.codes[name] ? undefined : `got ${got}`);
    }
  });

  // 6. Round trip with fresh WebCrypto keys: the page's own device key and
  //    a ring made through newKeyWith; seal to itself with sealWith, open.
  await step("round trip", async () => {
    core.call("ring_forget");
    const me = await newDeviceKey();
    const now = Date.now();
    const first = await core.newKeyWith(me.key, { device_id: me.id, now });
    const env = await core.sealWith(me.key, {
      from: me.id, to: me.id, recipient_enc_pk: first.statement.enc_pk, ts: now, ttl: 3600,
      payload: { seq: 1, type: "a2a.request", body: { hello: "world" } },
    });
    const opened = core.call("open", { device_id: me.id, envelope: env, paired: [me.id], state: null, now });
    check("round trip: opens", opened.payload.body.hello === "world" && opened.seq.status === "next");
    check("open: a missing state refused", codeOf(() => core.call("open", { device_id: me.id, envelope: env, paired: [me.id], now })) === "request.invalid");
    check("round trip: replay refused", codeOf(() => core.call("open", { device_id: me.id, envelope: env, paired: [me.id], state: opened.state, now })) === "envelope.replay");
    // The 30-day change, signed by the device key.
    const later = now + 30 * 86_400_000;
    check("rotation: due after 30 days", core.call("ring_status", { device_id: me.id, now: later }).rotation_due === true);
    const second = await core.newKeyWith(me.key, { device_id: me.id, now: later });
    const upd = core.call("statement_check_update", { statement: second.statement, device_id: me.id, pinned: first.statement });
    check("rotation: the owner takes the new statement", sameJson(upd.newer, second.statement));
    check("rotation: the old key is kept", core.call("ring_status", { device_id: me.id, now: later }).retired.length === 1);
    // An envelope sealed to the old key still opens.
    check("rotation: the old key still opens", codeOf(() => core.call("open", { device_id: me.id, envelope: env, paired: [me.id], state: null, now: now + 1000 })) === "ok");
    const pruned = core.call("ring_prune", { device_id: me.id, now: later + 14 * 86_400_000 });
    check("rotation: the old key goes after 14 days", pruned.pruned === 1);
    // A signer that is not the device: refused.
    const other = await newDeviceKey();
    check("outside signer: another key refused", (await codeOfAsync(() => core.newKeyWith(other.key, { device_id: me.id, now: later + 15 * 86_400_000 }))) === "key.bad_signature");
    check("seal: another key refused", (await codeOfAsync(() => core.sealWith(other.key, {
      from: me.id, to: me.id, recipient_enc_pk: second.statement.enc_pk, ts: now, ttl: 3600,
      payload: { seq: 2, type: "a2a.request", body: {} },
    }))) === "seal.bad_signature");
    core.call("ring_forget");
    check("forget: no keys left", codeOf(() => core.call("ring_status", { device_id: me.id, now })) === "key.no_ring");
  });

  // 7. The canonical form through the page's op, and malformed requests.
  await step("jcs and requests", async () => {
    check("jcs: canonical through the op", core.call("jcs", { text: '{"b":1,"a":[true,null]}' }) === '{"a":[true,null],"b":1}');
    check("jcs: non-integer refused", codeOf(() => core.call("jcs", { text: '{"a":1.5}' })) === "jcs.not_canonical");
    check("request: unknown op refused", codeOf(() => core.call("nope")) === "request.invalid");
    check("request: missing members refused", codeOf(() => core.call("seal", {})) === "request.invalid");
  });

  // 8. A friend's file (#1469, C68), with the shipped build as the friend's
  //    page and the test build as the other side: the size and kind limits
  //    before anything is sealed, a file sealed so only the owner's device
  //    opens it, the repo's blob vector opened through the page's own ops,
  //    and a key that is gone.
  await step("friend's file", async () => {
    const page = await loadCore(load("ship"));
    const other = core;
    other.call("ring_forget");
    const friend = await newDeviceKey();
    const owner = await newDeviceKey();
    const now = Date.now();
    const fk = await page.newKeyWith(friend.key, { device_id: friend.id, now });
    const ok = await other.newKeyWith(owner.key, { device_id: owner.id, now });
    const info = page.call("info");
    const max = info.friend_file_max_bytes;
    check("file: the limit is 64 MiB", max === 64 * 1024 * 1024);
    check("file: task and storage limits are exposed", info.friend_files_max_per_task === 4 && info.friend_task_files_max_bytes === 128 * 1024 * 1024 && info.friend_storage_per_friend_bytes === 256 * 1024 * 1024 && info.friend_storage_total_files === 1000);
    const text = (n) => new TextEncoder().encode("a".repeat(n));
    check("file: a text file over 16 KiB sealed", (await codeOfAsync(() => page.sealFile({ name: "notes.txt", bytes: text(16 * 1024 + 3) }))) === "ok");
    const fake = (size) => ({ name: "notes.bin", size, arrayBuffer: async () => { throw new Error("must not read"); } });
    check("file: one byte over, refused before reading", (await codeOfAsync(() => page.sealFile(fake(max + 1)))) === "file.too_large");
    check("file: a PDF accepted as opaque bytes", (await codeOfAsync(() => page.sealFile({ name: "r.pdf", bytes: text(4) }))) === "ok");
    check("file: binary is accepted", (await codeOfAsync(() => page.sealFile({ name: "a.bin", bytes: new Uint8Array([0xff, 0xfe, 0x00]) }))) === "ok");
    check("file: an executable-looking file is only bytes", (await codeOfAsync(() => page.sealFile({ name: "run.exe", bytes: new Uint8Array([0x4d, 0x5a]) }))) === "ok");
    check("file: a path-shaped name refused", (await codeOfAsync(() => page.sealFile({ name: "a/b.txt", bytes: text(1) }))) === "file.name");

    // The friend seals a 16 KiB+ File to the owner's device.
    const body = text(16 * 1024 + 7);
    const sealed = await page.sealFile(new File([body], "notes.md", { type: "text/markdown" }));
    check("file: the page gets no key", Object.keys(sealed).sort().join() === "ciphertext,handle,media_type,size");
    const blobId = "019a7a3e-6000-7000-8000-0000000000b1";
    const env = await page.sealWith(friend.key, {
      from: friend.id, to: owner.id, recipient_enc_pk: ok.statement.enc_pk, ts: now, ttl: 3600,
      payload: { seq: 1, type: "a2a.request", body: { message: { parts: [
        { text: "Summarise it." },
        { batonly_file: sealed.handle, blob_id: blobId, expires_at: now + 86_400_000 },
      ] } } },
    });
    check("file: the envelope carries no plaintext", !env.includes("aaaaaaaa"));
    const got = other.call("open", { device_id: owner.id, envelope: env, paired: [friend.id], state: null, now });
    const part = got.payload.body.message.parts[1];
    check("file: the owner's side gets the file part", part.url === `batonly-blob:${blobId}` && part.filename === "notes.md" && part.mediaType === "text/markdown");
    check("file: no key reaches script on the owner's side either", part.metadata["https://batonly.ai/ext/task/v1"].blob.key === undefined);
    const opened = other.openFile(part.batonly_file, sealed.ciphertext);
    check("file: opens whole on the owner's device", opened.size === body.length && opened.text === "a".repeat(body.length));
    check("file: the friend's own device cannot open it", codeOf(() => page.call("open", { device_id: friend.id, envelope: env, paired: [owner.id], state: null, now })) === "envelope.misrouted");
    check("file: sent once", (await codeOfAsync(() => page.sealWith(friend.key, {
      from: friend.id, to: owner.id, recipient_enc_pk: ok.statement.enc_pk, ts: now, ttl: 3600,
      payload: { seq: 2, type: "a2a.request", body: { f: { batonly_file: sealed.handle, blob_id: blobId, expires_at: now + 1 } } },
    }))) === "file.unknown");

    // The repo's blob vector, as files that come back to the page: the
    // other side seals the vector's references to the page; the page opens
    // the vector's ciphertexts with its own ops.
    const bv = vi.blob;
    for (const c of bv.cases.filter((c) => c.ciphertext)) {
      const backEnv = await other.sealWith(owner.key, {
        from: owner.id, to: friend.id, recipient_enc_pk: fk.statement.enc_pk, ts: now, ttl: 3600,
        payload: { seq: 1, type: "a2a.request", body: { artifacts: [{ parts: [{
          url: `batonly-blob:${c.ref.id}`, filename: "piece.txt", mediaType: "text/plain",
          metadata: { "https://batonly.ai/ext/task/v1": { blob: c.ref } },
        }] }] } },
      });
      const back = page.call("open", { device_id: friend.id, envelope: backEnv, paired: [owner.id], state: null, now });
      const p = back.payload.body.artifacts[0].parts[0];
      check(`file vector ${c.name}: no key in what open gives`, !JSON.stringify(back).includes(bv.key));
      const f = page.openFile(p.batonly_file, fromB64u(c.ciphertext));
      check(`file vector ${c.name}: opens in the page`, f.text === c.plaintext_utf8);
      const bad = fromB64u(c.ciphertext);
      bad[bad.length - 1] ^= 1;
      check(`file vector ${c.name}: a changed byte refused`, codeOf(() => page.openFile(p.batonly_file, bad)) === "file.decrypt");
      // The key is gone: forgotten, then a reload (a new core) without it.
      page.call("file_forget", { handle: p.batonly_file });
      check(`file vector ${c.name}: a forgotten key refused`, codeOf(() => page.openFile(p.batonly_file, fromB64u(c.ciphertext))) === "file.unknown");
    }
    const reloaded = await loadCore(load("ship"));
    reloaded.call("ring_load", { device_id: friend.id, stored: fk.stored });
    check("file: after a reload no key is held", codeOf(() => reloaded.openFile("AAAAAAAAAAAAAAAAAAAAAA", new Uint8Array(40))) === "file.unknown");
    // file_reopen of the stored envelope: new handles, nothing committed.
    const short = bv.cases.find((c) => c.name === "short");
    const shortEnv = await other.sealWith(owner.key, {
      from: owner.id, to: friend.id, recipient_enc_pk: fk.statement.enc_pk, ts: now, ttl: 3600,
      payload: { seq: 1, type: "a2a.request", body: { parts: [{
        url: `batonly-blob:${short.ref.id}`, filename: "piece.txt", mediaType: "text/plain",
        metadata: { "https://batonly.ai/ext/task/v1": { blob: short.ref } },
      }] } },
    });
    const first = reloaded.call("open", { device_id: friend.id, envelope: shortEnv, paired: [owner.id], state: null, now });
    reloaded.call("file_forget", { handle: first.payload.body.parts[0].batonly_file });
    const again = reloaded.call("file_reopen", { device_id: friend.id, envelope: shortEnv, paired: [owner.id], now });
    check("file: file_reopen gives only file parts, without keys", again.files.length === 1 && !JSON.stringify(again).includes(bv.key));
    check("file: a reopened file opens", reloaded.openFile(again.files[0].batonly_file, fromB64u(short.ciphertext)).text === short.plaintext_utf8);
    other.call("ring_forget");
  });

  // 9. The shipped build: no test ops; imports only the random source.
  await step("shipped build", async () => {
    const bytes = await load("ship");
    const mod = await WebAssembly.compile(bytes);
    const imports = WebAssembly.Module.imports(mod).map((i) => `${i.module}.${i.name}`);
    const onlyRandom = imports.length === 1 && imports[0] === "env.bc_random";
    check("shipped build: imports only env.bc_random", onlyRandom, onlyRandom ? undefined : imports.join(","));
    const ship = await loadCore(mod);
    check("shipped build: no test ops", ship.call("info").test_ops === false);
    for (const op of ["vectors", "vector_inputs", "test_seal_fixed", "test_key_from_secret", "refusal_cases"]) {
      check(`shipped build: ${op} refused`, codeOf(() => ship.call(op)) === "request.invalid");
    }
    const me = await newDeviceKey();
    const now = Date.now();
    const k = await ship.newKeyWith(me.key, { device_id: me.id, now });
    const env = await ship.sealWith(me.key, {
      from: me.id, to: me.id, recipient_enc_pk: k.statement.enc_pk, ts: now, ttl: 3600,
      payload: { seq: 1, type: "a2a.request", body: { n: 1 } },
    });
    check("shipped build: seals and opens", ship.call("open", { device_id: me.id, envelope: env, paired: [me.id], state: null, now }).payload.body.n === 1);
    // The test build's open accepts what the shipped build sealed.
    core.call("ring_load", { device_id: me.id, stored: k.stored });
    check("shipped build: the test build opens its envelope", codeOf(() => core.call("open", { device_id: me.id, envelope: env, paired: [me.id], state: null, now })) === "ok");
  });

  return results;
}
