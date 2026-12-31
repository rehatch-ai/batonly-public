// The owner channel as the list opens it (C67 part two, #1468): `openChannel({link, relayUrl})` returns at once
// with `{send, subscribe, stop}`, the stand-in's shape, while the core loads, the store opens, the friend's keys are
// made (a first open) or loaded (a friend coming back), and the real channel (owner-channel.mjs) starts on the relay.
// What the page sends meanwhile waits and goes in order; what comes back goes to every subscriber.
//
// Nothing here keeps a secret or reads one: the device key stays a CryptoKey the page cannot export (N8), read from
// the store only to give it to the relay connection for its sign-in, as key/friend-key.mjs keeps it.

import { FriendKey } from '../key/friend-key.mjs';
import { RECORD } from '../key/settings.mjs';
import { openOwnerChannel } from './owner-channel.mjs';
import { FRIEND_FILE_RULES, fileRulesFromCore } from '../card/file-rules.mjs';

/**
 * @param {object} o
 * @param {() => Promise<object>} o.loadCore          the core, loaded once (core.js `loadCore`)
 * @param {(opts?: {create?: boolean}) => Promise<any>} o.openStore  key/store.mjs `openStore`
 * @param {object} [o.locks]                           Web Locks (navigator.locks)
 * @param {string} o.pageRelay
 * @param {string} [o.fileStore]                       the build's file store origin (C38: a friend's file)
 * @param {typeof fetch} [o.fetch]                     tests only
 * @param {string} o.kind                              kind.mjs `deviceKind`
 * @param {(opts: object) => object} o.connect         makes the relay connection (relay/connection.mjs)
 * @param {() => number} [o.now]
 * @param {(e: unknown) => void} [o.onFailed]          the channel could not start (no core, no store, no key)
 * @param {(where: string, e: unknown) => void} [o.onDrop]  owner-channel.mjs `onDrop`
 * @returns {(args: {link: object|null, relayUrl: string|null}) => {send: Function, subscribe: Function, stop: Function, ready: Promise<boolean>}}
 */
export function realChannels(o) {
  return ({ link, relayUrl }) => {
    const subscribers = new Set();
    const waiting = [];
    let channel = null;
    let stopped = false;
    let rules = FRIEND_FILE_RULES;

    const ready = (async () => {
      // Stopped meanwhile (the list went to another screen): no store opened, no keys made, nothing started.
      const core = await o.loadCore();
      if (stopped) return false;
      // What the loaded core actually accepts: the page shows no larger cap or type promise than this.
      rules = fileRulesFromCore(core);
      const store = await o.openStore({ create: true });
      if (stopped) return false;
      let friendKey = await FriendKey.load({ core, store, locks: o.locks });
      if (!friendKey && !stopped) ({ friendKey } = await FriendKey.create({ core, store, locks: o.locks }));
      if (stopped) return false;
      const id = await store.get(RECORD.identity);
      if (stopped) return false;
      channel = openOwnerChannel({
        link, relayUrl, pageRelay: o.pageRelay, core, store, friendKey, deviceKey: id.key, kind: o.kind,
        connect: o.connect, now: o.now, onDrop: o.onDrop, locks: o.locks, fileStore: o.fileStore, fetch: o.fetch,
      });
      channel.subscribe((m) => { for (const f of [...subscribers]) f(m); });
      await channel.ready;
      for (const m of waiting.splice(0)) channel.send(m);
      return true;
    })().catch((e) => {
      o.onFailed?.(e);
      return false;
    });

    return {
      ready,
      /** The page's file rules from the loaded core (the supported limits before it loads). */
      get fileRules() { return rules; },
      send(msg) {
        if (stopped) return;
        if (channel && waiting.length === 0) channel.send(msg);
        else waiting.push(msg);
      },
      subscribe(fn) { subscribers.add(fn); return () => subscribers.delete(fn); },
      /** "Forget this browser": through the channel once it runs (the owner is told), else with nothing to tell. */
      async forget(forgetBrowser) {
        if (await ready && channel) return channel.forget(forgetBrowser);
        return forgetBrowser({ friendKey: null, owner: null, relay: null, locks: o.locks });
      },
      stop() {
        stopped = true;
        subscribers.clear();
        waiting.length = 0;
        try { channel?.stop(); } catch { /* already */ }
      },
    };
  };
}
