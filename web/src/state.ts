// Shared application state passed to views. Views are plain DOM code;
// the analysis view keeps its own module-level state (chat, code, current
// job) so tab switches do not lose the editor contents.

import type { CortexEnvClient } from "./api/client";
import type { Session } from "./auth/session";
import type { I18n } from "./i18n";
import type { Workspace } from "./data/workspace";

export type Tab = "analysis" | "history" | "usage" | "data" | "login";

export interface ActivityEntry {
  at: string;
  kind: "compose" | "submit" | "status" | "done" | "error" | "upload" | "cancel";
  text: string;
}

export interface AppContext {
  i18n: I18n;
  client: CortexEnvClient;
  session: Session | null;
  workspace: Workspace;
  activity: ActivityEntry[];
  setWorkspace(ws: Workspace): void;
  setSession(session: Session | null): void;
  navigate(tab: Tab): void;
  logActivity(kind: ActivityEntry["kind"], text: string): void;
  /** Show an error banner in the current view. */
  showError(error: unknown): void;
  /** Prefill the analysis code editor (used by History rerun). */
  prefillCode(code: string): void;
  /** Current tab, for views that need it. */
  currentTab: Tab;
}
