// CortexEnv Analyst — app shell.
// Hash routing: #/analysis, #/history, #/usage, #/data, #/login.
// Login is required for every tab except the login page itself; the
// session lives in sessionStorage only.

import { CortexEnvClient } from "./api/client";
import { ApiError } from "./api/errors";
import { clearSession, loadSession, saveSession, type Session } from "./auth/session";
import { createWorkspace, type Workspace } from "./data/workspace";
import { detectLocale, I18n, type Locale } from "./i18n";
import type { ActivityEntry, AppContext, Tab } from "./state";
import { renderAnalysis, prefillAnalysisCode } from "./views/analysis";
import { renderData } from "./views/data";
import { renderHistory } from "./views/history";
import { renderLogin } from "./views/login";
import { renderUsage } from "./views/usage";
import "./styles.css";

const TABS: Tab[] = ["analysis", "history", "usage", "data"];

const i18n = new I18n(detectLocale());
let session: Session | null = loadSession();
let workspace: Workspace = createWorkspace(session?.project ?? "default");
const activity: ActivityEntry[] = [];

const client = new CortexEnvClient(
  session?.baseUrl ?? "",
  session ? session.auth : null,
);

let currentTab: Tab = "analysis";

const app = document.getElementById("app") as HTMLElement;
const view = document.getElementById("view") as HTMLElement;
const banner = document.getElementById("banner") as HTMLElement;

const ctx: AppContext = {
  i18n,
  client,
  get session() {
    return session;
  },
  get workspace() {
    return workspace;
  },
  activity,
  get currentTab() {
    return currentTab;
  },
  setWorkspace(ws) {
    workspace = ws;
  },
  setSession(s) {
    session = s;
    if (s) {
      saveSession(s);
      client.setBaseUrl(s.baseUrl);
      client.setAuth(s.auth);
      workspace = createWorkspace(s.project);
    } else {
      clearSession();
      client.setAuth(null);
      workspace = createWorkspace("default");
    }
    renderHeader();
  },
  navigate(tab) {
    window.location.hash = `#/${tab}`;
  },
  logActivity(kind, text) {
    activity.push({ at: new Date().toISOString(), kind, text });
    if (activity.length > 100) activity.shift();
  },
  showError(error) {
    if (error instanceof ApiError && error.kind === "unauthorized") {
      ctx.setSession(null);
      ctx.navigate("login");
      return;
    }
    banner.textContent =
      error instanceof ApiError ? i18n.error(error.kind) : i18n.t("error.unknown");
    banner.hidden = false;
    window.setTimeout(() => {
      banner.hidden = true;
    }, 8000);
  },
  prefillCode(code) {
    prefillAnalysisCode(code);
  },
};

function renderHeader(): void {
  const header = document.getElementById("header") as HTMLElement;
  header.innerHTML = "";
  const brand = document.createElement("div");
  brand.className = "brand";
  const title = document.createElement("strong");
  title.textContent = i18n.t("app.title");
  const tag = document.createElement("span");
  tag.className = "muted";
  tag.textContent = i18n.t("app.tagline");
  brand.append(title, tag);

  const nav = document.createElement("nav");
  nav.setAttribute("aria-label", "main");
  for (const tab of TABS) {
    const link = document.createElement("a");
    link.href = `#/${tab}`;
    link.textContent = i18n.t(`nav.${tab}` as Parameters<typeof i18n.t>[0]);
    if (tab === currentTab) link.setAttribute("aria-current", "page");
    nav.appendChild(link);
  }

  const controls = document.createElement("div");
  controls.className = "header-controls";
  if (session) {
    const who = document.createElement("span");
    who.className = "muted";
    who.textContent = `${session.org} / ${session.project}`;
    controls.appendChild(who);
    const logout = document.createElement("button");
    logout.className = "btn btn-small";
    logout.type = "button";
    logout.textContent = i18n.t("nav.logout");
    logout.addEventListener("click", () => {
      ctx.setSession(null);
      ctx.navigate("login");
    });
    controls.appendChild(logout);
  }
  const langLabel = document.createElement("label");
  langLabel.className = "lang-label";
  langLabel.textContent = i18n.t("common.language");
  const langSelect = document.createElement("select");
  langSelect.setAttribute("aria-label", i18n.t("common.language"));
  for (const [value, label] of [
    ["en", "English"],
    ["my", "မြန်မာ"],
  ] as [Locale, string][]) {
    const opt = document.createElement("option");
    opt.value = value;
    opt.textContent = label;
    langSelect.appendChild(opt);
  }
  langSelect.value = i18n.locale;
  langSelect.addEventListener("change", () => {
    i18n.setLocale(langSelect.value as Locale);
    renderHeader();
    renderView();
  });
  langLabel.appendChild(langSelect);
  controls.appendChild(langLabel);

  header.append(brand, nav, controls);
}

function renderView(): void {
  view.innerHTML = "";
  banner.hidden = true;
  if (!session && currentTab !== "login") {
    currentTab = "login";
    window.location.hash = "#/login";
  }
  switch (currentTab) {
    case "analysis":
      renderAnalysis(ctx, view);
      break;
    case "history":
      renderHistory(ctx, view);
      break;
    case "usage":
      renderUsage(ctx, view);
      break;
    case "data":
      renderData(ctx, view);
      break;
    case "login":
    default:
      renderLogin(ctx, view);
      break;
  }
  renderHeader();
}

function routeFromHash(): Tab {
  const hash = window.location.hash.replace(/^#\/?/, "");
  if ((TABS as string[]).includes(hash) || hash === "login") return hash as Tab;
  return session ? "analysis" : "login";
}

window.addEventListener("hashchange", () => {
  currentTab = routeFromHash();
  renderView();
});

currentTab = routeFromHash();
renderView();
void app;
