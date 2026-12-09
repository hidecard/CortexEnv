// My data: export history as JSON and clear local data.
// Server-side deletion of individual jobs lives on the History tab
// (DELETE /v1/executions/:id, terminal jobs only). Clearing local data
// removes the workspace files and the session credential from this
// browser; it does not delete anything on the server.

import { el } from "../analysis/render";
import { clearWorkspace } from "../data/workspace";
import type { AppContext } from "../state";

export function renderData(ctx: AppContext, container: HTMLElement): void {
  const { i18n } = ctx;
  const t = (id: Parameters<typeof i18n.t>[0]) => i18n.t(id);
  container.innerHTML = "";

  const card = el("section", { class: "card" });
  card.appendChild(el("h2", {}, t("data.title")));

  const exportBtn = el("button", { class: "btn", type: "button" }, t("data.exportHistory"));
  exportBtn.addEventListener("click", async () => {
    try {
      const all = [];
      let cursor: string | null = null;
      do {
        const page = await ctx.client.listExecutions(100, cursor);
        all.push(...page.jobs);
        cursor = page.next_cursor;
      } while (cursor);
      const blob = new Blob([JSON.stringify(all, null, 2)], { type: "application/json" });
      const url = URL.createObjectURL(blob);
      const a = el("a", { href: url, download: "cortexenv-my-history.json" }) as HTMLAnchorElement;
      a.click();
      URL.revokeObjectURL(url);
    } catch (err) {
      ctx.showError(err);
    }
  });
  card.append(exportBtn, el("p", { class: "hint" }, t("data.exportHint")));
  card.appendChild(el("p", { class: "muted" }, t("data.deleteJob")));

  const clearBtn = el("button", { class: "btn btn-danger", type: "button" }, t("data.clearLocal"));
  const cleared = el("p", { class: "muted", role: "status" });
  cleared.hidden = true;
  clearBtn.addEventListener("click", () => {
    ctx.setWorkspace(clearWorkspace(ctx.workspace));
    ctx.setSession(null);
    cleared.textContent = t("data.cleared");
    cleared.hidden = false;
  });
  card.append(clearBtn, el("p", { class: "hint" }, t("data.clearLocalHint")), cleared);
  container.appendChild(card);
}
