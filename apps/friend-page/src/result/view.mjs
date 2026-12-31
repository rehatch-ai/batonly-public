// Draws one task's state and its result files into `container`, from model.mjs.
// Plain DOM, text only: every state word, relative path, saved name and refusal
// line goes in as text, never as markup. The only URL the view makes is a blob
// URL for a download the friend asked for; it never loads anything from another
// origin and never sets a link from data.
//
// `mountResult(container, {record, ownerName, limits, sizes, loadResultFile, onSave})`
// returns `{update(record), redraw(), destroy(), screen(), task()}`.
//
// `record` is the task-run core's record shape (`task-run.mjs`). `loadResultFile(path,
// {maxBytes})` fetches one result file's bytes through the connector interface
// (the production transport is not built yet; tests use `test/task-run-stub.mjs`).
// It may resolve to bytes (`ArrayBuffer`, a typed array, a `Blob`), `{bytes}`, or
// `{code}` (`result.unavailable`, `result.failed`, ...). `onSave` is for the
// owner's app; without it the browser saves the file to the friend's device.

import { RESULT_LIMITS, makeResultLimits, resultScreen } from './model.mjs';

const REFUSAL_CODES = new Set([
  'result.too_many', 'result.unsafe_name', 'result.too_large', 'result.total_too_large', 'result.unavailable', 'result.failed',
]);

function refusalCode(value) {
  if (value === 'result.gone') return 'result.unavailable';
  return typeof value === 'string' && REFUSAL_CODES.has(value) ? value : 'result.failed';
}

/** Save bytes to the friend's device, under the safe name the model chose. */
export function saveResultFile(doc, { bytes, name, type = 'application/octet-stream' }) {
  const win = doc.defaultView;
  if (!win?.Blob || !win?.URL?.createObjectURL) throw Object.assign(new Error('no download support'), { code: 'result.failed' });
  const url = win.URL.createObjectURL(new win.Blob([bytes], { type }));
  const a = doc.createElement('a');
  a.setAttribute('href', url);
  a.setAttribute('download', name);
  a.hidden = true;
  (doc.body ?? doc.documentElement)?.append(a);
  a.click();
  a.remove();
  win.setTimeout(() => win.URL.revokeObjectURL(url), 1000);
}

async function bytesOf(value) {
  if (value === null || value === undefined) return null;
  if (value instanceof ArrayBuffer) return new Uint8Array(value);
  if (ArrayBuffer.isView(value)) return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
  if (typeof value === 'object' && typeof value.arrayBuffer === 'function') return new Uint8Array(await value.arrayBuffer());
  if (typeof value === 'object' && 'bytes' in value) return bytesOf(value.bytes);
  if (typeof value === 'object' && 'data' in value) return bytesOf(value.data);
  if (typeof value === 'string') return new TextEncoder().encode(value);
  return null;
}

export function mountResult(container, {
  record = null,
  ownerName = null,
  limits = RESULT_LIMITS,
  sizes = null,
  loadResultFile = null,
  onSave = null,
  fileStates = new Map(),
} = {}) {
  const doc = container.ownerDocument;
  const lim = makeResultLimits(limits);
  let current = record;
  let stopped = false;
  const drafts = fileStates instanceof Map ? fileStates : new Map(Object.entries(fileStates));
  const savedBytes = new Map();
  let lastScreen = null;

  const el = (tag, cls) => {
    const n = doc.createElement(tag);
    if (cls) n.setAttribute('class', cls);
    return n;
  };

  const root = el('section', 'result');
  const heading = el('h2', 'result-heading');
  const line = el('p', 'result-line');
  const filesBox = el('div', 'result-files');
  const filesHeading = el('h3', 'result-files-heading');
  const refusalLine = el('p', 'result-refusal');
  refusalLine.setAttribute('role', 'status');
  const list = el('ul', 'result-file-list');
  filesBox.append(filesHeading, refusalLine, list);
  root.append(heading, line, filesBox);
  container.replaceChildren(root);

  const fileEls = new Map();

  function rowFor(file) {
    let item = fileEls.get(file.key);
    if (!item) {
      const li = el('li', 'result-file');
      const name = el('span', 'result-file-name');
      const size = el('span', 'result-file-size');
      const b = el('button', 'result-download');
      b.setAttribute('type', 'button');
      const said = el('p', 'result-file-said');
      said.setAttribute('role', 'status');
      li.append(name, size, b, said);
      const created = { li, name, size, b, said, file };
      b.addEventListener('click', () => { void download(created); });
      fileEls.set(file.key, created);
      item = created;
    }
    item.file = file;
    if (item.name.textContent !== file.label) item.name.textContent = file.label;
    if (item.size.textContent !== file.sizeLabel) item.size.textContent = file.sizeLabel;
    item.size.hidden = file.sizeLabel === '';
    if (item.b.textContent !== file.buttonLabel) item.b.textContent = file.buttonLabel;
    item.b.setAttribute('data-file', file.path ?? '');
    if (file.disabled) item.b.setAttribute('disabled', '');
    else item.b.removeAttribute('disabled');
    if (item.said.textContent !== file.said) item.said.textContent = file.said;
    item.said.hidden = file.said === '';
    item.li.setAttribute('data-state', file.state);
    return item;
  }

  function draw() {
    if (stopped) return;
    const screen = resultScreen(current, { ownerName, limits: lim, sizes, fileStates: drafts });
    lastScreen = screen;
    if (heading.textContent !== screen.heading) heading.textContent = screen.heading;
    if (line.textContent !== screen.line) line.textContent = screen.line;
    line.hidden = screen.line === '';
    if (filesHeading.textContent !== screen.filesHeading) filesHeading.textContent = screen.filesHeading;
    filesHeading.hidden = screen.filesHeading === '';
    if (refusalLine.textContent !== screen.refusal) refusalLine.textContent = screen.refusal;
    refusalLine.hidden = screen.refusal === '';
    filesBox.hidden = screen.filesHeading === '' && screen.refusal === '' && screen.files.length === 0;

    const keep = new Map();
    const rows = [];
    for (const file of screen.files) {
      const item = rowFor(file);
      keep.set(file.key, item);
      rows.push(item.li);
    }
    for (const [key, item] of fileEls) if (!keep.has(key)) { item.li.remove(); fileEls.delete(key); }
    rows.forEach((li, i) => {
      if (list.childNodes[i] !== li) list.insertBefore(li, list.childNodes[i] ?? null);
    });
  }

  async function download(item) {
    const file = item.file;
    if (stopped || !file || file.disabled || file.state === 'downloading') return;
    if (typeof loadResultFile !== 'function') {
      drafts.set(file.key, { state: 'refused', code: 'result.failed' });
      draw();
      return;
    }
    drafts.set(file.key, { state: 'downloading' });
    draw();
    let payload;
    try {
      payload = await loadResultFile(file.path, { maxBytes: lim.maxFileBytes });
    } catch (e) {
      drafts.set(file.key, { state: 'refused', code: refusalCode(e?.code) });
      draw();
      return;
    }
    if (stopped) return;
    if (payload && typeof payload === 'object' && typeof payload.code === 'string') {
      drafts.set(file.key, { state: 'refused', code: refusalCode(payload.code) });
      draw();
      return;
    }
    if (payload && typeof payload === 'object' && payload.ok === false) {
      drafts.set(file.key, { state: 'refused', code: refusalCode(payload.code) });
      draw();
      return;
    }
    let bytes;
    try {
      bytes = await bytesOf(payload);
    } catch {
      bytes = null;
    }
    if (stopped) return;
    if (!bytes) {
      drafts.set(file.key, { state: 'refused', code: 'result.failed' });
      draw();
      return;
    }
    if (bytes.byteLength > lim.maxFileBytes) {
      drafts.set(file.key, { state: 'refused', code: 'result.too_large' });
      draw();
      return;
    }
    let otherBytes = 0;
    for (const [key, n] of savedBytes) if (key !== file.key) otherBytes += n;
    if (otherBytes + bytes.byteLength > lim.maxTotalBytes) {
      drafts.set(file.key, { state: 'refused', code: 'result.total_too_large' });
      draw();
      return;
    }
    try {
      if (typeof onSave === 'function') {
        const saved = await onSave({ name: file.name, type: 'application/octet-stream', bytes });
        if (saved === false) throw Object.assign(new Error('save failed'), { code: 'result.failed' });
      } else {
        saveResultFile(doc, { bytes, name: file.name });
      }
    } catch (e) {
      drafts.set(file.key, { state: 'refused', code: refusalCode(e?.code) });
      draw();
      return;
    }
    if (stopped) return;
    savedBytes.set(file.key, bytes.byteLength);
    drafts.set(file.key, { state: 'saved', code: null });
    draw();
  }

  draw();
  return {
    update(next) {
      current = next;
      draw();
    },
    redraw: draw,
    destroy() {
      stopped = true;
      fileEls.clear();
      container.replaceChildren();
    },
    screen: () => lastScreen,
    task: () => current,
  };
}
