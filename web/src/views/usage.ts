// Usage and quota dashboard.
// - Server metrics (GET /metrics, Prometheus text) when the account has
//   the Operator role; on 403 a plain-language note replaces the panel.
// - The account's own history counts (from GET /v1/executions) always work
//   and are shown regardless of role.
// - The documented server defaults (4 concurrent runs per principal,
//   10 per org) are shown as configuration, not as live quota readings —
//   the API exposes no live quota endpoint.

import { ApiError } from "../api/errors";
import { el } from "../analysis/render";
import type { AppContext } from "../state";

interface Metrics {
  [name: string]: number;
}

export function parseMetrics(text: string): Metrics {
  const out: Metrics = {};
  for (const line of text.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;
    const parts = trimmed.split(/\s+/);
    if (parts.length >= 2) {
      const value = Number(parts[1]);
      if (Number.isFinite(value)) out[parts[0] as string] = value;
    }
  }
  return out;
}

const METRIC_LABELS: [string, string][] = [
  ["cortexenv_jobs_stored", "usage.jobsTotal"],
  ["cortexenv_artifacts_uploaded_total", "usage.artifactsUp"],
  ["cortexenv_artifacts_downloaded_total", "usage.artifactsDown"],
  ["cortexenv_auth_failures_total", "usage.authFailures"],
  ["cortexenv_executions_timed_out_total", "usage.timeouts"],
  ["cortexenv_queue_depth", "usage.queueDepth"],
  ["cortexenv_jobs_in_flight", "usage.inFlight"],
];

export function renderUsage(ctx: AppContext, container: HTMLElement): void {
  const { i18n } = ctx;
  const t = (id: Parameters<typeof i18n.t>[0]) => i18n.t(id);
  container.innerHTML = "";

  const card = el("section", { class: "card" });
  card.appendChild(el("h2", {}, t("usage.title")));
  card.appendChild(el("p", { class: "hint" }, t("usage.defaultsNote")));

  const metricsBox = el("div", { class: "metrics-grid" });
  const note = el("p", { class: "muted" });
  const ownBox = el("div", { class: "metrics-grid" });
  const ownTitle = el("h3", {}, t("usage.jobsByState"));
  card.append(metricsBox, note, ownTitle, ownBox);
  container.appendChild(card);

  function metricCard(label: string, value: string): HTMLElement {
    const div = el("div", { class: "metric-card" });
    div.appendChild(el("div", { class: "metric-value" }, value));
    div.appendChild(el("div", { class: "metric-label" }, label));
    return div;
  }

  void (async () => {
    try {
      const text = await ctx.client.metricsText();
      const metrics = parseMetrics(text);
      for (const [name, labelId] of METRIC_LABELS) {
        const value = metrics[name];
        metricsBox.appendChild(metricCard(t(labelId as Parameters<typeof i18n.t>[0]), value === undefined ? "—" : String(value)));
      }
    } catch (err) {
      if (err instanceof ApiError && (err.kind === "forbidden" || err.kind === "unauthorized")) {
        note.textContent = `${t("usage.unavailable")} ${t("usage.unavailableHint")}`;
      } else if (err instanceof ApiError) {
        note.textContent = i18n.error(err.kind);
      } else {
        note.textContent = i18n.t("error.unknown");
      }
    }
  })();

  void (async () => {
    try {
      const page = await ctx.client.listExecutions(100, null);
      const byState = new Map<string, number>();
      for (const job of page.jobs) byState.set(job.state, (byState.get(job.state) ?? 0) + 1);
      if (byState.size === 0) {
        ownBox.appendChild(el("p", { class: "muted" }, t("history.empty")));
        return;
      }
      for (const [stateName, count] of [...byState.entries()].sort()) {
        ownBox.appendChild(metricCard(stateName, String(count)));
      }
    } catch {
      ownBox.appendChild(el("p", { class: "muted" }, t("history.empty")));
    }
  })();
}
