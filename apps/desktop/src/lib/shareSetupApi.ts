// The one place the setup screens reach the Rust side: G8's commands (#1178),
// mapped to the screens' own shapes. Nothing else in the setup screens may
// import the `api`.
import { api, type HermesChecked, type HermesFrom, type ShareCheck, type ShareDetected } from "./api";
import type { CheckLine, CheckStatus, DetectView, FoundRuntime } from "./shareSetup";

/** The check's coded lines and whether the app can see the shared agent uses an API key. */
export type CheckResult = { lines: CheckLine[]; apiKeySeen: boolean };

/** What `share_detect` found, as the screen's list. OpenClaw counts only with its program; the version text is the backend's (G2). */
export function detectView(d: ShareDetected): DetectView {
  const found: FoundRuntime[] = [];
  // OpenClaw counts with its program, or (#1351, a Mac) with its settings and a program not found: then it is said so.
  const oc = d.openclaw;
  if (oc && (oc.program || oc.problem === "program_not_found")) {
    const row: FoundRuntime = { runtime: "openclaw", version: oc.version, verdict: oc.verdict };
    if (oc.problem !== undefined) row.problem = oc.problem;
    if (oc.version_problem !== undefined) row.versionProblem = oc.version_problem;
    found.push(row);
  }
  if (d.hermes) {
    const row: FoundRuntime = { runtime: "hermes", version: d.hermes.version, verdict: d.hermes.verdict };
    if (d.hermes.version_problem !== undefined) row.versionProblem = d.hermes.version_problem;
    found.push(row);
  }
  // `existing` stays null: `share_detect` says only whether the folder is set up (#1490), not how or with what.
  const hermesFound = (d.hermes_found ?? []).map((f) => {
    const row = { folder: f.folder, version: f.version, verdict: f.verdict };
    return f.version_problem !== undefined ? { ...row, versionProblem: f.version_problem } : row;
  });
  return { found, existing: null, hermesFound, setUp: d.set_up === true };
}

/** The check's coded lines: a line with no code has no sentence to show, and a skipped check says nothing. */
export function checkLines(c: ShareCheck): CheckLine[] {
  const lines: CheckLine[] = [];
  let uncodedFail = false;
  for (const l of c.checks) {
    if (l.status === "fail" && l.code === undefined) uncodedFail = true;
    if (l.status === "skip" || l.code === undefined) continue;
    // A missing key is a warning for someone running the connector by hand (a shell can export it), but the service the
    // app starts never has it: here it stops sharing, so it fails the check.
    const status = l.code === "model_key_not_set" ? "fail" : (l.status as CheckStatus);
    lines.push({ code: l.code, status, params: { ...(l.params ?? {}) } });
  }
  // A failing check with no sentence of its own must still stop "Continue", and still say something needs fixing next
  // to a coded failure such as a gateway that is not answering yet (#1496): the marker stands for every dropped one.
  if (!c.ok && (uncodedFail || !lines.some((l) => l.status === "fail")))
    lines.push({ code: "check_failed", status: "fail", params: {} });
  return lines;
}

/** The check's lines and API-key fact, from `share_check`'s answer. */
export function checkResult(c: ShareCheck): CheckResult {
  return { lines: checkLines(c), apiKeySeen: c.apiKeySeen === true };
}

export const shareSetupApi = {
  detect: async (): Promise<DetectView> => detectView(await api.shareDetect()),
  /** Hermes' model key, once; from the `sharing` window, no question (C47 part C). */
  saveKey: async (key: string): Promise<{ serviceHoldsKey: boolean; restarted?: false }> => {
    const r = await api.shareKeySave(key);
    return r.restarted === false
      ? { serviceHoldsKey: r.serviceHoldsKey === true, restarted: false }
      : { serviceHoldsKey: r.serviceHoldsKey === true };
  },
  check: async (): Promise<CheckResult> => checkResult(await api.shareCheck()),
  /** #1516: remove what the check offers, after the system question. */
  removeSettings: async (): Promise<void> => {
    await api.shareOpenclawRemoveDefaults();
  },
  /** #1516: "Put them back" from the backup a failed removal named, after the system question. */
  restoreSettings: async (backup: string): Promise<void> => {
    await api.shareOpenclawRestoreSettings(backup);
  },
  /** #1342: a row of the search, or the system's file window; checked as a new program. `null`: closed with nothing. */
  chooseHermes: (from: HermesFrom): Promise<HermesChecked | null> => api.shareHermesChoose(from),
};
