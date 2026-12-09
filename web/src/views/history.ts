// Execution history: server-side cursor pagination, client-side
// search/filter over the loaded page(s). Detail view shows stdout/stderr
// and artifacts; rerun copies the code back to the Analysis tab.

import { ApiError } from "../api/errors";
import type { JobRecord, JobState } from "../api/types";
import { el, renderArtifact, renderConsole } from "../analysis/render";
import type { AppContext } from "../state";
import { formatDateTime, formatDurationMs, shortId } from "../utils/format";

const PAGE_SIZE = 20;

export function renderHistory(ctx: AppContext, container: HTMLElement): void {
  const { i18n } = ctx;
  const t = (id: Parameters<typeof i18n.t>[0]) => i18n.t(id);
  container.innerHTML = "";

  const card = el("section", { class: "card" });
  card.appendChild(el("h2", {}, t("history.title")));

  const toolbar = el("div", { class: "toolbar" });
  const search = el("input", {
    type: "search",
    placeholder: t("history.search"),
    "aria-label": t("history.search"),
  }) as HTMLInputElement;
  const filter = el("select", { "aria-label": t("history.filterAll") }) as HTMLSelectElement;
  filter.appendChild(el("option", { value: "" }, t("history.filterAll")));
  for (const s of ["queued", "starting", "running", "completed", "failed", "timed_out", "cancelled", "expired"] as JobState[]) {
    filter.appendChild(el("option", { value: s }, s));
  }
  const exportBtn = el("button", { class: "btn", type: "button" }, t("history.export"));
  toolbar.append(search, filter, exportBtn);
  card.appendChild(toolbar);

  const list = el("div", { class: "history-list" });
  const statusLine = el("p", { class: "muted", "aria-live": "polite" });
  const loadMoreBtn = el("button", { class: "btn", type: "button" }, t("history.loadMore"));
  loadMoreBtn.hidden = true;
  card.append(list, statusLine, loadMoreBtn);
  container.appendChild(card);

  let jobs: JobRecord[] = [];
  let cursor: string | null = null;
  let loading = false;

  function visible(): JobRecord[] {
    const q = search.value.trim().toLowerCase();
    const f = filter.value;
    return jobs.filter((job) => {
      if (f && job.state !== f) return false;
      if (!q) return true;
      const hay = `${job.id} ${job.request.code} ${job.error ?? ""}`.toLowerCase();
      return hay.includes(q);
    });
  }

  function renderList(): void {
    list.innerHTML = "";
    const shown = visible();
    if (shown.length === 0) {
      list.appendChild(el("p", { class: "muted" }, t("history.empty")));
      return;
    }
    for (const job of shown) {
      const item = el("article", { class: "history-item" });
      const head = el("div", { class: "history-head" });
      head.appendChild(el("strong", {}, shortId(job.id)));
      head.appendChild(el("span", { class: `state state-${job.state}` }, job.state));
      head.appendChild(el("span", { class: "muted" }, formatDateTime(job.created_at)));
      head.appendChild(
        el("span", { class: "muted" }, `${job.request.language} · ${formatDurationMs(job.result?.duration_ms ?? null)}`),
      );
      item.appendChild(head);
      const codePreview = el("pre", { class: "code-preview" }, job.request.code.slice(0, 200));
      item.appendChild(codePreview);
      if (job.error) item.appendChild(el("p", { class: "error-text" }, job.error));
      const actions = el("div", { class: "history-actions" });
      const viewBtn = el("button", { class: "btn btn-small", type: "button" }, t("history.view"));
      const rerunBtn = el("button", { class: "btn btn-small", type: "button" }, t("run.rerun"));
      const deleteBtn = el("button", { class: "btn btn-small", type: "button" }, t("history.delete"));
      const detail = el("div", { class: "history-detail" });
      detail.hidden = true;
      viewBtn.addEventListener("click", () => {
        detail.hidden = !detail.hidden;
        if (!detail.hidden && detail.childNodes.length === 0) {
          if (job.result) {
            renderConsole(job.result, detail);
            for (const entry of job.result.artifacts) {
              void renderArtifact(detail, entry, (sha) => ctx.client.downloadArtifact(sha), {
                download: t("results.download"),
                open: t("results.open"),
              });
            }
          } else {
            detail.appendChild(el("p", { class: "muted" }, job.error ?? "—"));
          }
        }
      });
      rerunBtn.addEventListener("click", () => {
        ctx.prefillCode(job.request.code);
        ctx.navigate("analysis");
      });
      deleteBtn.addEventListener("click", async () => {
        if (!window.confirm(t("history.deleteConfirm"))) return;
        try {
          await ctx.client.deleteExecution(job.id);
          jobs = jobs.filter((j) => j.id !== job.id);
          renderList();
        } catch (err) {
          ctx.showError(err);
        }
      });
      actions.append(viewBtn, rerunBtn, deleteBtn);
      item.append(actions, detail);
      list.appendChild(item);
    }
  }

  async function loadPage(): Promise<void> {
    if (loading) return;
    loading = true;
    statusLine.textContent = i18n.t("common.loading");
    try {
      const page = await ctx.client.listExecutions(PAGE_SIZE, cursor);
      jobs = [...jobs, ...page.jobs];
      cursor = page.next_cursor;
      loadMoreBtn.hidden = cursor === null;
      renderList();
      statusLine.textContent = `${jobs.length} jobs`;
    } catch (err) {
      if (err instanceof ApiError) statusLine.textContent = i18n.error(err.kind);
      else statusLine.textContent = i18n.t("error.unknown");
    } finally {
      loading = false;
    }
  }

  search.addEventListener("input", renderList);
  filter.addEventListener("change", renderList);
  loadMoreBtn.addEventListener("click", () => void loadPage());
  exportBtn.addEventListener("click", () => {
    const blob = new Blob([JSON.stringify(visible(), null, 2)], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = el("a", { href: url, download: "cortexenv-history.json" }) as HTMLAnchorElement;
    a.click();
    URL.revokeObjectURL(url);
  });

  void loadPage();
}
