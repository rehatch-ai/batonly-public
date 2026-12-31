// Types for core.js (#1431, C30). The ops and their members are documented in
// apps/friend-page/core-wasm/src/lib.rs.

/** A refusal: `code` is stable (for `open`, the errors.md envelope code). */
export declare class CoreError extends Error {
  readonly code: string;
  readonly detail: string;
  /** For `open` refusals: should_reply, authenticated, paired, header. */
  readonly extra: Record<string, unknown>;
}

export declare function toB64u(bytes: ArrayBuffer | Uint8Array): string;
export declare function fromB64u(text: string): Uint8Array;

export interface EncKeyStatement {
  device_id: string;
  enc_pk: string;
  kid: string;
  created_at: string;
  expires_at: string;
  sig: string;
}

export interface PayloadIn {
  seq: number;
  type: string;
  body: Record<string, unknown>;
  reply_to?: string;
}

export interface SealArgs {
  from: string;
  to: string;
  /** The peer's X25519 key, from its verified statement (base64url). */
  recipient_enc_pk: string;
  /** ms since the epoch. */
  ts: number;
  /** seconds, 60 to 2,592,000. */
  ttl: number;
  payload: PayloadIn;
}

/**
 * What `open` gives. Every file part in `payload` comes without its key:
 * it carries `batonly_file` (a handle for `openFile`) or
 * `batonly_file_refused` (a code) instead.
 */
export interface Opened {
  header: Record<string, unknown>;
  payload: { v: number; seq: number; type: string; reply_to?: string; body: Record<string, unknown> };
  via_pairing: boolean;
  seq: { status: "next" | "gap" | "filled_gap" | "stale"; gap?: unknown; evicted?: unknown };
  /** The receiver state with this envelope committed: store it. */
  state: unknown;
}

/**
 * Where a friend's file goes in a `seal` payload: the core puts the A2A
 * file part, with the file's key, in its place (C68).
 */
export interface FilePlaceholder {
  batonly_file: string;
  /** The relay's blob ID from `blob.put`. */
  blob_id: string;
  /** ms since the epoch, as the relay answered. */
  expires_at: number;
}

/** What `sealFile` gives: upload `ciphertext`, then name `handle` in a FilePlaceholder. */
export interface SealedFile {
  handle: string;
  ciphertext: Uint8Array;
  size: number;
  media_type: string;
}

/** A file that came back, checked whole. */
export interface OpenedFile {
  name: string | null;
  media_type: string | null;
  size: number;
  bytes: Uint8Array;
  /** The file as text when it is a text kind and UTF-8; otherwise null. Show only as text. */
  text: string | null;
}

export interface Core {
  call(op: "info"): {
    core: string;
    test_ops: boolean;
    friend_file_max_bytes: number;
    friend_files_max_per_task: number;
    friend_task_files_max_bytes: number;
    friend_storage_per_friend_bytes: number;
    friend_storage_per_friend_files: number;
    friend_storage_total_bytes: number;
    friend_storage_total_files: number;
    page_open_max_bytes: number;
  };
  call(op: "seal", args: SealArgs): { id: string; signing_input: string };
  call(op: "seal_finish", args: { id: string; sig: string }): { envelope: string };
  call(
    op: "open",
    args: {
      device_id: string;
      envelope: string;
      paired: string[];
      /** While joining by six words: the inviter's `pair.*` opens before the pair is saved. */
      joining_inviter?: string | null;
      /** While joining by an invite link: the owner's `invite.accept`/`invite.decline` (never with joining_inviter). */
      joining_owner?: string | null;
      /**
       * The state the last `open` returned (null only before the first).
       * One `open` at a time across tabs; store the returned state before
       * acting on the payload.
       */
      state: unknown;
      now: number;
    },
  ): Opened;
  call(op: "key_new", args: { device_id: string; now: number }): { signing_input: string };
  call(op: "key_finish", args: { sig: string }): { statement: EncKeyStatement; stored: string };
  call(op: "ring_load", args: { device_id: string; stored: string }): { statement: EncKeyStatement };
  call(
    op: "ring_status",
    args: { device_id: string; now: number },
  ): { statement: EncKeyStatement; rotation_due: boolean; retired: { kid: string; retired_at: string }[] };
  call(op: "ring_prune", args: { device_id: string; now: number }): { pruned: number; stored: string };
  call(op: "ring_forget"): null;
  call(op: "statement_verify", args: { statement: unknown; device_id: string }): EncKeyStatement;
  call(
    op: "statement_check_update",
    args: { statement: unknown; device_id: string; pinned: EncKeyStatement },
  ): { newer: EncKeyStatement } | { already_pinned: true };
  call(op: "jcs", args: { text: string }): string;
  call(op: "verify", args: { device_id: string; ctx: string; msg: string; sig: string }): boolean;
  call(
    op: "file_seal",
    args: { name: string; data: string },
  ): { handle: string; ciphertext: string; size: number; media_type: string };
  call(
    op: "file_open",
    args: { handle: string; ciphertext: string },
  ): { name: string | null; media_type: string | null; size: number; data: string; is_text: boolean };
  call(op: "file_forget", args: { handle: string }): null;
  /** New handles for a stored envelope's file parts; nothing committed, no payload. */
  call(
    op: "file_reopen",
    args: { device_id: string; envelope: string; paired: string[]; now: number },
  ): { files: Record<string, unknown>[] };
  call(op: string, args?: Record<string, unknown>): unknown;

  /** seal, sign with WebCrypto, seal_finish: the envelope's JSON text. */
  sealWith(deviceKey: CryptoKey, args: SealArgs): Promise<string>;
  /** Check and seal a friend's file; the content key stays in the core. */
  sealFile(file: File | { name: string; bytes: ArrayBuffer | Uint8Array }): Promise<SealedFile>;
  /** Check and open a file that came back, by its `batonly_file` handle. */
  openFile(handle: string, ciphertext: Uint8Array): OpenedFile;
  /** key_new, sign with WebCrypto, key_finish. */
  newKeyWith(
    deviceKey: CryptoKey,
    args: { device_id: string; now: number },
  ): Promise<{ statement: EncKeyStatement; stored: string }>;
}

export declare function loadCore(
  source: BufferSource | WebAssembly.Module | Response | Promise<Response>,
): Promise<Core>;
