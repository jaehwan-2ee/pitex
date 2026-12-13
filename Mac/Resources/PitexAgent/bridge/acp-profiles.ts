// Per-CLI settings for the shared ACP adapter (acp-adapter.ts). Each profile
// names one official CLI that speaks the Agent Client Protocol on stdio and
// signs in through its own login. Pitex never reads that CLI's credential
// or session files. Every profile: no authenticate call (an auth error from
// session/new, session/load or session/prompt reads as signed out), no client
// fs or terminal methods, models and effort only from the `model` and
// `thought_level` config options, and editor instructions through
// `_meta.antigravity.systemPrompt.append` when `initialize` advertises it.

export interface AcpProfile {
  /** Adapter id (PITEX_CLI_ADAPTER) and the provider label on models and commands. */
  id: string;
  displayName: string;
  /** Executable base name looked up on PATH and in the usual install folders. */
  binary: string;
  /** Environment variable that names an explicit binary. */
  pathEnv: string;
  args: readonly string[];
  /**
   * Per-process CLI settings folder written before launch and passed through `flag`,
   * computed relative to `appDataDepth` segments beneath HOME so the user's global
   * CLI settings stay untouched while enforcing edit approval.
   */
  cliSettings?: {
    flag: string;
    appDataDepth: number;
    settings: Record<string, unknown>;
  };
  /**
   * Permission mode forced (and checked) after session/new, session/load and before every
   * prompt, unless the user picked another one of `modes` for this conversation.
   */
  forceMode: string | null;
  /** CLI mode ids the user may pick in the mode picker. Empty hides it. Never a bypass mode. */
  modes: readonly string[];
  /** Mirror the CLI's own sessions for this project into the history list (session/list). */
  importSessions: boolean;
  /** Replayed history after session/load stays out of the live stream until this much quiet. */
  replayQuietMs: number;
  /** Keep the turn open after end_turn while a foreground command is still running. */
  deferTurnOnRunningTools: boolean;
  /** Shown once per bridge run, on the first host command, when the CLI is available. */
  notice?: string;
  missing: string;
  signedOut: string;
  keyringLocked?: string;
  noResume: string;
}

/**
 * `agy acp` (Antigravity CLI 1.5 or later). agy runs its own tools and asks
 * through session/request_permission, so Pitex advertises no fs or terminal
 * methods. `--sandbox` keeps the CLI's own containment on. `--cli_dir_name`
 * points at a per-process temp folder with `toolPermission: "request-review"`
 * so file edits ask before applying in `default` mode without touching the
 * user's global settings or sign-in. Pitex never passes
 * `--dangerously-skip-permissions`.
 */
export const AGY: AcpProfile = {
  id: "agy",
  displayName: "Antigravity CLI",
  binary: "agy",
  pathEnv: "AGY_PATH",
  args: ["acp", "--sandbox", "--disable-telemetry"],
  // Measured on agy 1.5.29: --cli_dir_name joins onto two subdirectories under HOME,
  // redirecting settings.json while keeping sign-in, conversations, and MCP config shared.
  // "request-review" lets workspace reads proceed and routes edit_file/write_file/run_command
  // through session/request_permission with diffs in default mode, while still honoring accept-edits.
  cliSettings: {
    flag: "--cli_dir_name",
    appDataDepth: 2,
    settings: { toolPermission: "request-review" },
  },
  forceMode: "default",
  // agy acp advertises these plus `auto`; `auto` and --dangerously-skip-permissions are never offered.
  modes: ["default", "accept-edits", "plan"],
  importSessions: true,
  replayQuietMs: 200,
  deferTurnOnRunningTools: true,
  missing:
    "Antigravity CLI was not found. Install the official Antigravity CLI, then run `agy` and sign in.",
  signedOut: "Antigravity CLI is not logged in. Run `agy` in a terminal and sign in, then try again.",
  keyringLocked:
    "Antigravity CLI could not read the system keyring. Unlock it, run `agy` in a terminal and sign in, then try again.",
  noResume:
    "This Antigravity CLI cannot resume a saved session (it does not advertise loadSession). Start a new conversation.",
};
