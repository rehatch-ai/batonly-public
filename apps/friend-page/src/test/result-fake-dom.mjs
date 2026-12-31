// A very small stand-in for the browser's DOM, enough to run view.mjs under
// plain Node. It makes no HTML, so a view that tried to use innerHTML would
// fail. Tests only.

export function createFakeDocument() {
  const events = { created: [], revoked: [], downloads: [], focus: null, timers: [] };
  const win = {
    listeners: {},
    Blob: class { constructor(parts, opts) { this.parts = parts; this.type = opts?.type; } },
    URL: {
      createObjectURL: (b) => { events.created.push(b); return `blob:fake/${events.created.length}`; },
      revokeObjectURL: (u) => { events.revoked.push(u); },
    },
    setTimeout(fn) { events.timers.push(fn); return events.timers.length; },
  };

  class Node {
    constructor(tag) {
      this.tag = tag;
      this.attrs = new Map();
      this.kids = [];
      this.parentNode = null;
      this.listeners = {};
    }
    get ownerDocument() { return doc; }
    get isText() { return this.tag === '#text'; }
    get id() { return this.attrs.get('id') ?? ''; }
    set id(v) { this.attrs.set('id', String(v)); }
    get hidden() { return this.attrs.has('hidden'); }
    set hidden(v) { if (v) this.attrs.set('hidden', ''); else this.attrs.delete('hidden'); }
    setAttribute(k, v) { this.attrs.set(k, String(v)); }
    getAttribute(k) { return this.attrs.get(k) ?? null; }
    hasAttribute(k) { return this.attrs.has(k); }
    removeAttribute(k) { this.attrs.delete(k); }
    append(...kids) {
      for (const k of kids) {
        const n = typeof k === 'string' ? text(k) : k;
        if (n.parentNode) n.parentNode.kids = n.parentNode.kids.filter((x) => x !== n);
        n.parentNode = this;
        this.kids.push(n);
      }
    }
    get childNodes() { return this.kids; }
    insertBefore(n, ref) {
      n.remove?.();
      const i = ref ? this.kids.indexOf(ref) : -1;
      n.parentNode = this;
      if (i < 0) this.kids.push(n); else this.kids.splice(i, 0, n);
      return n;
    }
    replaceChildren(...kids) { for (const k of this.kids) k.parentNode = null; this.kids = []; this.append(...kids); }
    remove() { if (this.parentNode) { this.parentNode.kids = this.parentNode.kids.filter((k) => k !== this); this.parentNode = null; } }
    set textContent(s) { this.replaceChildren(); if (s !== '') this.append(text(String(s))); }
    get textContent() { return this.isText ? this.data : this.kids.map((k) => k.textContent).join(''); }
    addEventListener(t, f) { (this.listeners[t] ||= []).push(f); }
    removeEventListener(t, f) { this.listeners[t] = (this.listeners[t] || []).filter((x) => x !== f); }
    fire(t, e = {}) { for (const f of this.listeners[t] || []) f({ target: this, stopPropagation() {}, preventDefault() {}, ...e }); }
    click() {
      if (this.tag === 'a' && this.attrs.has('download')) events.downloads.push({ href: this.attrs.get('href'), name: this.attrs.get('download') });
      this.fire('click');
    }
    focus() { doc.activeElement = this; events.focus = this; }
    all() { return this.kids.flatMap((k) => (k.isText ? [] : [k, ...k.all()])); }
    querySelectorAll(sel) {
      const parts = sel.trim().split(/\s+/).map((p) => {
        if (p.startsWith('#')) return (n) => n.attrs.get('id') === p.slice(1);
        const m = /^([a-z0-9]*)(?:\.([\w-]+))?(?:\[([\w-]+)(?:="([^"]*)")?\])?$/.exec(p);
        if (!m) throw new Error(`fake DOM: selector ${sel}`);
        const [, t, c, a, v] = m;
        return (n) => (!t || n.tag === t) && (!c || (n.attrs.get('class') ?? '').split(/\s+/).includes(c)) && (!a || (n.attrs.has(a) && (v === undefined || n.attrs.get(a) === v)));
      });
      const last = parts.pop();
      return this.all().filter((n) => {
        if (!last(n)) return false;
        let i = parts.length - 1;
        for (let p = n.parentNode; p && p !== this.parentNode && i >= 0; p = p.parentNode) if (parts[i](p)) i--;
        return i < 0;
      });
    }
    querySelector(sel) { return this.querySelectorAll(sel)[0] ?? null; }
    isShown() { for (let n = this; n; n = n.parentNode) if (n.attrs?.has('hidden')) return false; return true; }
  }
  const text = (data) => Object.assign(new Node('#text'), { data });
  const doc = {
    defaultView: win,
    activeElement: null,
    body: new Node('body'),
    documentElement: new Node('html'),
    createElement: (tag) => new Node(tag),
    createTextNode: text,
  };
  win.document = doc;
  const container = doc.createElement('main');
  return { doc, events, container };
}
