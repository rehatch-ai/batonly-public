// The owner's setup-once screen (Phase 3, slice X10): the approved
// sharing-step words and tick, the state shape the backend gives, and the
// app's own words for each state and error. Friend text never appears here:
// every value is the owner's own agent, skill or sign-in state.

export type BoxSetupBlocker =
  | "record_unreadable"
  | "find_failed"
  | "no_agent"
  | "agent_not_supported"
  | "skills_failed"
  | "not_accepted"
  | "sign_in_failed"
  | "sign_in_required";

export type BoxSetupAgentKind = "claude-code" | "codex";
export type BoxSetupSignInState = "signed_out" | "signing_in" | "signed_in" | "needs_attention";

export type BoxSetupSkill = {
  name: string;
  label: string;
  description?: string;
  enabled: boolean;
  available: boolean;
  why?: string;
};

export type BoxSetupCoded = { code: string };

export type BoxSetupAgent = {
  kind: BoxSetupAgentKind;
  version: string | null;
  supported: boolean;
};

export type BoxSetupCompleted = {
  agent: BoxSetupAgentKind;
  version: string | null;
  words_version: number;
};

/** The saved completion summary (`box_setup_record`): checks the saved program without signing in. */
export type BoxSetupRecord = {
  complete: boolean;
  agent: "claude-code" | "codex" | null;
  version: string | null;
  /** The saved program is missing, untested or needs setup again. */
  needs_finish: boolean;
};

export type BoxSetupView = {
  complete: boolean;
  recovery_agent?: BoxSetupAgentKind | null;
  agent: BoxSetupAgent | null;
  find_error: BoxSetupCoded | null;
  skills: BoxSetupSkill[];
  skills_error: BoxSetupCoded | null;
  sign_in: { state: BoxSetupSignInState | null; error: BoxSetupCoded | null };
  accepted: boolean;
  words_version: number;
  blockers: BoxSetupBlocker[];
  can_continue: boolean;
  completed: BoxSetupCompleted | null;
  record_error: BoxSetupCoded | null;
};

/** Owner-approved sharing-step words, word for word (X10). */
export const SHARING_STEP_WORDS =
  "Your agent works for your friend on your computer, in a closed-off space, using your sign-in. A friend's task can get to that sign-in. A personal subscription is meant for your own use.";

/** Owner-approved tick text, word for word (X10). */
export const SHARING_STEP_TICK = "I understand, and I choose to share.";

export const TITLE = "Set up sharing once";
export const AGENT_TITLE = "Your agent";
export const SHARING_TITLE = "Before you share";
export const SKILLS_TITLE = "Skills";
export const SKILLS_LINE = "Only your selected skills are copied. Built-in features such as web search may still be available. Batonly asks the agent to disable account connections. Skills that need those connections may not work.";
export const SKILLS_NONE = "No skills found for this agent.";
export const SKILLS_FAILED = "Batonly couldn't read your skills. Try again.";
export const SKILL_UNAVAILABLE = "Can't be switched on right now.";
export const SIGN_IN_TITLE = "Sign in once";
export const SIGN_IN_LINE = "Sign in inside the closed-off space. Batonly never sees or keeps your sign-in.";
export const SIGN_IN_BUTTON = "Sign in";
export const SIGN_IN_TRY_AGAIN = "Try again";
export const SIGN_IN_STARTING = "Waiting for you to finish signing in…";
export const SIGN_IN_NEEDS_ATTENTION = "Finish signing in to continue.";
export const SIGN_IN_READY = "Signed in.";
export const SIGN_IN_FAILED = "Sign-in couldn't start. Try again.";
export const SIGN_IN_UNAVAILABLE = "Sign-in isn't available in this build yet.";
export const CONTINUE = "Continue";
export const CHECK_AGAIN = "Try again";
export const RECHECK_LINE = "Choose Continue to save this installation. If sharing is on, turn it off in Settings under Sharing, then turn it back on in My agent to use the new installation.";
export const READ_FAILED = "Batonly couldn't read the setup. Try again.";
export const TICK_FAILED = "Batonly couldn't save that, so it is as it was. Try again.";
export const SWITCH_FAILED = "Batonly couldn't change that, so it is as it was. Try again.";
export const CONTINUE_FAILED = "Batonly couldn't finish the setup. Try again.";
export const COMPLETE_TITLE = "You're all set";
export const COMPLETE_LINE = "Sharing is set up. An agent update can pause new tasks until Batonly supports that version.";

export const NO_AGENT = "This agent isn't installed on this computer yet. Install it, then try again.";
export const FIND_FAILED = "Batonly couldn't check for your agent. Try again.";

export function agentTitle(kind: BoxSetupAgentKind): string {
  return kind === "claude-code" ? "Claude Code" : "Codex";
}

export function agentFoundLine(agent: BoxSetupAgent): string {
  return agent.version ? `${agentTitle(agent.kind)} ${agent.version}` : agentTitle(agent.kind);
}

export function agentNotSupportedLine(agent: BoxSetupAgent): string {
  const tested = agent.kind === "claude-code" ? "Claude Code 2.1.358" : "Codex 0.180.0";
  return `Batonly couldn't verify ${agentFoundLine(agent)} for sharing. Sharing is paused. Install ${tested} and try again, or update Batonly.`;
}

/** The app's own sentence for a backend code. */
export function errorLine(code: string | null | undefined): string {
  switch (code) {
    case "no_agent":
      return NO_AGENT;
    case "agent_not_supported":
    case "program_missing":
      return "Sharing is paused. Restore a tested install and retry setup, or update Batonly.";
    case "find_failed":
      return FIND_FAILED;
    case "skills_failed":
      return SKILLS_FAILED;
    case "skill_failed":
      return SWITCH_FAILED;
    case "not_accepted":
    case "words_changed":
      return "Tick the box above to continue.";
    case "sign_in_required":
      return SIGN_IN_NEEDS_ATTENTION;
    case "sign_in_failed":
      return SIGN_IN_FAILED;
    case "no_real_box":
      return SIGN_IN_UNAVAILABLE;
    case "record_unreadable":
      return "Batonly couldn't read the saved setup. Try again.";
    case "save_failed":
      return CONTINUE_FAILED;
    case "already_complete":
      return COMPLETE_LINE;
    default:
      return CONTINUE_FAILED;
  }
}
