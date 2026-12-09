// Login session, stored in sessionStorage ONLY — never localStorage.
// Closing the tab (or logging out) drops the credential. The credential
// itself is never written to disk by this app, never put in a URL, and
// never logged.
//
// There is no /v1/me endpoint on the server, so the frontend cannot learn
// the principal id or roles from the API. Login is verified by calling
// GET /v1/executions (200 = credential accepted, 401 = rejected). Role
// gated features (metrics, audit) are attempted and degrade gracefully
// on 403 instead of being hidden behind a guessed role.

import type { AuthKind } from "../api/client";

export interface Session {
  baseUrl: string;
  auth: { kind: AuthKind; credential: string };
  /** Display label for the organisation this session belongs to. */
  org: string;
  /** Local workspace/project name (client-side only — the API has no
   *  project model yet; see web/README.md). */
  project: string;
  loggedInAt: string;
}

const SESSION_KEY = "cortexenv.session.v1";
const ORG_HISTORY_KEY = "cortexenv.orgs.v1";

export function loadSession(): Session | null {
  try {
    const raw = sessionStorage.getItem(SESSION_KEY);
    if (!raw) return null;
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object") return null;
    const s = parsed as Partial<Session>;
    if (
      typeof s.baseUrl !== "string" ||
      !s.auth ||
      typeof s.auth !== "object" ||
      (s.auth.kind !== "api-key" && s.auth.kind !== "jwt") ||
      typeof s.auth.credential !== "string" ||
      s.auth.credential.length === 0
    ) {
      return null;
    }
    return {
      baseUrl: s.baseUrl,
      auth: { kind: s.auth.kind, credential: s.auth.credential },
      org: typeof s.org === "string" && s.org ? s.org : "default",
      project: typeof s.project === "string" && s.project ? s.project : "default",
      loggedInAt: typeof s.loggedInAt === "string" ? s.loggedInAt : new Date().toISOString(),
    };
  } catch {
    return null;
  }
}

export function saveSession(session: Session): void {
  sessionStorage.setItem(SESSION_KEY, JSON.stringify(session));
  rememberOrg(session.org);
}

export function clearSession(): void {
  sessionStorage.removeItem(SESSION_KEY);
}

/** Organisations used before, for the picker. Labels only — not secrets. */
export function orgHistory(): string[] {
  try {
    const raw = localStorage.getItem(ORG_HISTORY_KEY);
    if (!raw) return ["default"];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return ["default"];
    const orgs = parsed.filter((v): v is string => typeof v === "string" && v.length > 0);
    return orgs.length > 0 ? orgs.slice(0, 8) : ["default"];
  } catch {
    return ["default"];
  }
}

function rememberOrg(org: string): void {
  try {
    const orgs = [org, ...orgHistory().filter((o) => o !== org)].slice(0, 8);
    localStorage.setItem(ORG_HISTORY_KEY, JSON.stringify(orgs));
  } catch {
    // Non-fatal: history is a convenience only.
  }
}
