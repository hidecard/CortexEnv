// Analysis view: workspace + upload, natural-language chat (template
// composer), Python code editor, run/stop/cancel/retry/rerun, live console
// (WebSocket with polling fallback), table + artifact results.
//
// Module-level state survives tab switches; the view re-renders from it.

import { ApiError } from "../api/errors";
import { followJob, type FollowHandle } from "../api/stream";
import type { ApprovalRecord, JobStatus } from "../api/types";
import { artifactsForCode, composeAnalysis } from "../analysis/templates";
import { el, extractTable, renderArtifact, renderConsole, renderTable } from "../analysis/render";
import { addFile, removeFile, selectedDataset } from "../data/workspace";
import { validateAndLoad } from "../data/files";
import type { AppContext } from "../state";
import { formatBytes, formatDurationMs } from "../utils/format";

interface ChatMessage {
  role: "user" | "assistant";
  text: string;
}

const state = {
  messages: [] as ChatMessage[],
  code: "",
  timeoutSec: 60,
  jobId: null as string | null,
  jobStatus: null as JobStatus | null,
  transport: null as "websocket" | "polling" | null,
  follow: null as FollowHandle | null,
  error: null as string | null,
  errorDetail: null as string | null,
  artifactCleanups: [] as (() => void)[],
  approvals: [] as ApprovalRecord[],
  finalApproved: false,
  approvalNote: null as string | null,
};

export function prefillAnalysisCode(code: string): void {
  state.code = code;
}

function resetRun(): void {
  state.follow?.stop();
  state.follow = null;
  state.jobId = null;
  state.jobStatus = null;
  state.error = null;
  state.errorDetail = null;
  state.finalApproved = false;
  state.approvalNote = null;
}

export function renderAnalysis(ctx: AppContext, container: HTMLElement): void {
  const { i18n } = ctx;
  const t = (id: Parameters<typeof i18n.t>[0]) => i18n.t(id);
  container.innerHTML = "";
  state.artifactCleanups.forEach((fn) => fn());
  state.artifactCleanups = [];

  const grid = el("div", { class: "analysis-grid" });

  // ---- Workspace + upload ---------------------------------------------
  const wsCard = el("section", { class: "card", "aria-label": t("workspace.title") });
  wsCard.appendChild(el("h2", {}, `${t("workspace.title")} — ${ctx.session?.project ?? "default"}`));
  const fileList = el("ul", { class: "file-list" });
  const uploadError = el("p", { class: "error-text", role: "alert" });
  uploadError.hidden = true;

  function refreshFiles(): void {
    fileList.innerHTML = "";
    if (ctx.workspace.files.length === 0) {
      fileList.appendChild(el("li", { class: "muted" }, t("workspace.empty")));
      return;
    }
    for (const file of ctx.workspace.files) {
      const li = el("li", { class: "file-item" });
      const label = el("button", { class: "file-name", type: "button" }, file.name);
      label.addEventListener("click", () => {
        ctx.setWorkspace({ ...ctx.workspace, selectedFile: file.name });
        refreshFiles();
      });
      if (ctx.workspace.selectedFile === file.name) label.classList.add("selected");
      li.appendChild(label);
      li.appendChild(
        el(
          "span",
          { class: "muted" },
          ` ${file.kind} · ${formatBytes(file.size)}` +
            (file.rowCount !== null ? ` · ${file.rowCount} ${t("upload.rows")}` : "") +
            (file.columns.length > 0 ? ` · ${file.columns.length} ${t("upload.columns")}` : ""),
        ),
      );
      if (file.note === "parquet") {
        li.appendChild(el("p", { class: "hint" }, t("upload.parquetNote")));
      } else if (file.note === "embed_too_big") {
        li.appendChild(el("p", { class: "hint" }, t("upload.embedTooBig")));
      }
      const remove = el("button", { class: "btn btn-small", type: "button" }, t("upload.remove"));
      remove.addEventListener("click", () => {
        ctx.setWorkspace(removeFile(ctx.workspace, file.name));
        refreshFiles();
      });
      li.appendChild(remove);
      fileList.appendChild(li);
    }
    const ds = selectedDataset(ctx.workspace);
    if (ds && ds.previewRows.length > 0) {
      const preview = el("div", { class: "preview" });
      preview.appendChild(el("h3", {}, `${ds.name} — ${t("results.table")}`));
      preview.appendChild(renderTable(ds.columns, ds.previewRows, 5));
      fileList.appendChild(preview);
    }
  }

  const dropZone = el("div", { class: "drop-zone", tabindex: "0", role: "button" }, t("upload.dropHint"));
  const fileInput = el("input", {
    type: "file",
    accept: ".csv,.json,.parquet",
    multiple: "true",
    hidden: "true",
    "aria-label": t("upload.choose"),
  }) as HTMLInputElement;
  const chooseBtn = el("button", { class: "btn", type: "button" }, t("upload.choose"));
  chooseBtn.addEventListener("click", () => fileInput.click());
  dropZone.addEventListener("click", () => fileInput.click());
  dropZone.addEventListener("keydown", (e) => {
    if (e.key === "Enter" || e.key === " ") fileInput.click();
  });
  dropZone.addEventListener("dragover", (e) => {
    e.preventDefault();
    dropZone.classList.add("drag-over");
  });
  dropZone.addEventListener("dragleave", () => dropZone.classList.remove("drag-over"));
  dropZone.addEventListener("drop", (e) => {
    e.preventDefault();
    dropZone.classList.remove("drag-over");
    if (e.dataTransfer?.files) void handleFiles(e.dataTransfer.files);
  });
  fileInput.addEventListener("change", () => {
    if (fileInput.files) void handleFiles(fileInput.files);
    fileInput.value = "";
  });

  async function handleFiles(files: FileList): Promise<void> {
    uploadError.hidden = true;
    for (const file of Array.from(files)) {
      const result = await validateAndLoad(file);
      if ("error" in result) {
        const e = result.error;
        const msg =
          e.kind === "too_big"
            ? `${e.name} ${t("upload.tooBig")}`
            : e.kind === "bad_type"
              ? `${e.name} ${t("upload.badType")}`
              : e.kind === "bad_parquet"
                ? `${e.name} ${t("upload.badParquet")}`
                : e.kind === "bad_csv"
                  ? `${e.name} ${t("upload.badCsv")}`
                  : `${e.name} ${t("upload.badJson")}`;
        uploadError.textContent = msg;
        uploadError.hidden = false;
        continue;
      }
      ctx.setWorkspace(addFile(ctx.workspace, result.dataset));
      ctx.logActivity("upload", `${result.dataset.name} (${formatBytes(result.dataset.size)})`);
      refreshFiles();
      // Parquet files get their columns/rows/preview from the server
      // analysis endpoint (Phase 19, TODO 370) instead of the old
      // "cannot be analysed yet" note. On failure (server unreachable
      // or an unreadable file) the note stays and the file remains
      // listed without a preview — analysis is best-effort here.
      if (result.dataset.kind === "parquet") {
        try {
          const analysis = await ctx.client.analyzeDataset(
            result.dataset.name,
            result.dataset.bytes,
          );
          const previewRows = analysis.sample_rows.map((row) => {
            const rec: Record<string, string> = {};
            for (const col of analysis.columns) {
              const value = row[col.name];
              rec[col.name] = value === null || value === undefined ? "" : String(value);
            }
            return rec;
          });
          ctx.setWorkspace(
            addFile(ctx.workspace, {
              ...result.dataset,
              columns: analysis.columns.map((col) => col.name),
              rowCount: analysis.num_rows,
              previewRows,
              note: null,
            }),
          );
          refreshFiles();
        } catch {
          // Keep the parquet note; the file stays usable as a stored
          // upload, just without columns/preview.
        }
      }
    }
  }

  wsCard.append(el("h3", {}, t("upload.title")), dropZone, chooseBtn, fileInput, uploadError, fileList);
  refreshFiles();

  // ---- Chat ------------------------------------------------------------
  const chatCard = el("section", { class: "card", "aria-label": t("chat.title") });
  chatCard.appendChild(el("h2", {}, t("chat.title")));
  chatCard.appendChild(el("p", { class: "hint" }, t("chat.composerNote")));
  const chatLog = el("div", { class: "chat-log", "aria-live": "polite" });
  function refreshChat(): void {
    chatLog.innerHTML = "";
    for (const m of state.messages) {
      const bubble = el("div", { class: `chat-msg chat-${m.role}` }, m.text);
      chatLog.appendChild(bubble);
    }
    chatLog.scrollTop = chatLog.scrollHeight;
  }
  const promptInput = el("textarea", {
    rows: "2",
    placeholder: t("chat.placeholder"),
    "aria-label": t("chat.placeholder"),
  }) as HTMLTextAreaElement;
  const sendBtn = el("button", { class: "btn btn-primary", type: "button" }, t("chat.send"));
  sendBtn.addEventListener("click", () => {
    const prompt = promptInput.value.trim();
    if (!prompt) return;
    const ds = selectedDataset(ctx.workspace);
    state.messages.push({ role: "user", text: prompt });
    if (!ds) {
      state.messages.push({ role: "assistant", text: t("chat.noDataset") });
      refreshChat();
      promptInput.value = "";
      return;
    }
    const composed = composeAnalysis(prompt, ds);
    if (composed.code) {
      state.code = composed.code;
      codeInput.value = composed.code;
      state.messages.push({
        role: "assistant",
        text: `Composed Python for “${prompt}” — review it in the editor below, then run it. Intents: ${composed.intents.join(", ") || "summary"}.`,
      });
      ctx.logActivity("compose", prompt);
    } else {
      const reason = composed.warnings.includes("parquet_unavailable")
        ? t("chat.parquetNoCodegen")
        : t("upload.embedTooBig");
      state.messages.push({ role: "assistant", text: reason });
    }
    promptInput.value = "";
    refreshChat();
  });
  const chatForm = el("div", { class: "chat-form" });
  chatForm.append(promptInput, sendBtn);
  chatCard.append(chatLog, chatForm);
  refreshChat();

  // ---- Activity ---------------------------------------------------------
  const activityCard = el("section", { class: "card", "aria-label": t("chat.activity") });
  activityCard.appendChild(el("h2", {}, t("chat.activity")));
  const activityList = el("ul", { class: "activity-list" });
  function refreshActivity(): void {
    activityList.innerHTML = "";
    for (const entry of ctx.activity.slice(-20).reverse()) {
      activityList.appendChild(
        el("li", {}, `${new Date(entry.at).toLocaleTimeString()} — ${entry.text}`),
      );
    }
  }
  activityCard.appendChild(activityList);
  refreshActivity();

  // ---- Approvals (Phase 9 destructive-action gate) ----------------------
  // Results are drafts until a user approves them: "Mark result as
  // final" (in the Results card) requests a `finalize_result`
  // approval, and approving it here flips the badge to Final.
  const approvalCard = el("section", { class: "card", "aria-label": t("approval.title") });
  approvalCard.appendChild(el("h2", {}, t("approval.title")));
  approvalCard.appendChild(el("p", { class: "hint" }, t("results.finalHint")));
  const approvalList = el("ul", { class: "activity-list" });
  const approvalNote = el("p", { class: "muted", "aria-live": "polite" });
  const approvalRefreshBtn = el("button", { class: "btn btn-small", type: "button" }, t("approval.refresh"));
  approvalRefreshBtn.addEventListener("click", () => void refreshApprovals());
  approvalCard.append(approvalList, approvalNote, approvalRefreshBtn);

  function refreshApprovalList(): void {
    approvalList.innerHTML = "";
    if (state.approvalNote) approvalNote.textContent = state.approvalNote;
    if (state.approvals.length === 0) {
      approvalList.appendChild(el("li", { class: "muted" }, t("approval.none")));
      return;
    }
    for (const a of state.approvals) {
      const li = el(
        "li",
        {},
        `${a.action} — ${a.target} — ${a.status} · ${a.reason} (${t("approval.expires")} ${new Date(a.expires_at).toLocaleTimeString()})`,
      );
      if (a.status === "pending") {
        const approve = el("button", { class: "btn btn-small", type: "button" }, t("approval.approve"));
        approve.addEventListener("click", async () => {
          await ctx.client.approveApproval(a.id);
          await refreshApprovals();
        });
        const deny = el("button", { class: "btn btn-small", type: "button" }, t("approval.deny"));
        deny.addEventListener("click", async () => {
          await ctx.client.denyApproval(a.id);
          await refreshApprovals();
        });
        li.append(approve, deny);
      }
      approvalList.appendChild(li);
    }
  }

  async function refreshApprovals(): Promise<void> {
    try {
      const res = await ctx.client.listApprovals();
      state.approvals = res.approvals;
      state.finalApproved = res.approvals.some(
        (a) => a.action === "finalize_result" && a.status === "approved" && a.job_id === state.jobId,
      );
      refreshApprovalList();
      refreshFinalBadge();
    } catch (err) {
      // An older server has no /v1/approvals route; the gate simply
      // does not exist there, so a 404 is not an error here.
      if (err instanceof ApiError && err.kind === "not_found") return;
      showRunError(err);
    }
  }

  // ---- Code + run controls ----------------------------------------------
  const runCard = el("section", { class: "card run-card", "aria-label": t("run.codeLabel") });
  runCard.appendChild(el("h2", {}, t("run.codeLabel")));
  runCard.appendChild(el("p", { class: "hint" }, t("run.editCodeHint")));
  const codeInput = el("textarea", {
    class: "code-editor",
    rows: "14",
    spellcheck: "false",
    "aria-label": t("run.codeLabel"),
  }) as HTMLTextAreaElement;
  codeInput.value = state.code;
  codeInput.addEventListener("input", () => {
    state.code = codeInput.value;
  });
  const timeoutLabel = el("label", { for: "run-timeout" }, t("run.timeoutLabel"));
  const timeoutInput = el("input", {
    id: "run-timeout",
    type: "number",
    min: "1",
    max: "300",
    value: String(state.timeoutSec),
  }) as HTMLInputElement;
  timeoutInput.addEventListener("change", () => {
    const v = Number(timeoutInput.value);
    if (Number.isFinite(v) && v >= 1 && v <= 300) state.timeoutSec = v;
  });
  const controls = el("div", { class: "run-controls" });
  const runBtn = el("button", { class: "btn btn-primary", type: "button" }, t("run.run")) as HTMLButtonElement;
  const stopBtn = el("button", { class: "btn", type: "button" }, t("run.stop")) as HTMLButtonElement;
  const retryBtn = el("button", { class: "btn", type: "button" }, t("run.retry")) as HTMLButtonElement;
  const rerunBtn = el("button", { class: "btn", type: "button" }, t("run.rerun")) as HTMLButtonElement;
  stopBtn.disabled = true;
  retryBtn.disabled = true;
  rerunBtn.disabled = true;
  controls.append(runBtn, stopBtn, retryBtn, rerunBtn, timeoutLabel, timeoutInput);

  const statusLine = el("p", { class: "status-line", "aria-live": "polite" });
  const errorBox = el("div", { class: "error-box", role: "alert" });
  errorBox.hidden = true;

  function showRunError(err: unknown): void {
    if (err instanceof ApiError) {
      state.error = i18n.error(err.kind);
      state.errorDetail = err.serverMessage ?? `${err.status ?? ""} ${err.message}`;
      if (err.kind === "unauthorized") {
        ctx.showError(err);
        return;
      }
    } else if (err instanceof Error) {
      state.error = err.message;
      state.errorDetail = null;
    } else {
      state.error = i18n.t("error.unknown");
      state.errorDetail = null;
    }
    errorBox.innerHTML = "";
    errorBox.appendChild(el("p", {}, state.error));
    if (state.errorDetail) {
      const details = el("details");
      details.appendChild(el("summary", {}, i18n.t("common.details")));
      details.appendChild(el("pre", {}, state.errorDetail));
      errorBox.appendChild(details);
    }
    errorBox.hidden = false;
    ctx.logActivity("error", state.error);
  }

  async function submitRun(code: string): Promise<void> {
    resetRun();
    errorBox.hidden = true;
    runBtn.disabled = true;
    runBtn.textContent = t("run.running");
    stopBtn.disabled = false;
    retryBtn.disabled = true;
    rerunBtn.disabled = true;
    statusLine.textContent = "queued";
    ctx.logActivity("submit", `run submitted (${code.length} chars)`);
    try {
      const jobId = await ctx.client.executeAsync({
        code,
        mode: "analyze",
        limits: { timeout_ms: state.timeoutSec * 1000 },
        artifacts: artifactsForCode(code),
        idempotencyKey: crypto.randomUUID(),
      });
      state.jobId = jobId;
      statusLine.textContent = `running — ${jobId.slice(0, 8)}`;
      state.follow = followJob(ctx.client, jobId, {
        onStatus: (status) => {
          state.jobStatus = status;
          if (status.status === "running") {
            statusLine.textContent = `running — ${jobId.slice(0, 8)} (${state.transport ?? "…"})`;
            return;
          }
          runBtn.disabled = false;
          runBtn.textContent = t("run.run");
          stopBtn.disabled = true;
          retryBtn.disabled = false;
          rerunBtn.disabled = false;
          if (status.status === "completed") {
            statusLine.textContent = `completed in ${formatDurationMs(status.result.duration_ms)}`;
            ctx.logActivity("done", `job ${jobId.slice(0, 8)} completed`);
            renderResults();
          } else {
            statusLine.textContent = `failed — ${status.error}`;
            ctx.logActivity("error", status.error);
            errorBox.innerHTML = "";
            errorBox.appendChild(el("p", {}, plainError(status.error)));
            errorBox.hidden = false;
            renderResults();
          }
        },
        onError: (err) => showRunError(err),
        onTransport: (transport) => {
          state.transport = transport;
        },
      });
    } catch (err) {
      runBtn.disabled = false;
      runBtn.textContent = t("run.run");
      stopBtn.disabled = true;
      showRunError(err);
    }
  }

  /** Map server-side failure strings to plain language where possible. */
  function plainError(message: string): string {
    const lower = message.toLowerCase();
    if (lower.includes("timed out")) return i18n.t("error.timed_out");
    if (lower.includes("isolation")) return i18n.t("error.isolation_unavailable");
    if (lower.includes("cancelled")) return t("run.cancelled");
    return message;
  }

  runBtn.addEventListener("click", () => {
    if (!state.code.trim()) return;
    void submitRun(state.code);
  });
  stopBtn.addEventListener("click", async () => {
    if (!state.jobId) return;
    try {
      await ctx.client.cancelExecution(state.jobId);
      ctx.logActivity("cancel", `job ${state.jobId.slice(0, 8)} cancel requested`);
      statusLine.textContent = t("run.cancelled");
    } catch (err) {
      showRunError(err);
    }
  });
  retryBtn.addEventListener("click", () => {
    if (!state.code.trim()) return;
    void submitRun(state.code);
  });
  rerunBtn.addEventListener("click", () => {
    if (!state.code.trim()) return;
    void submitRun(state.code);
  });

  runCard.append(codeInput, controls, statusLine, errorBox);

  // ---- Console ----------------------------------------------------------
  const consoleCard = el("section", { class: "card", "aria-label": t("console.title") });
  consoleCard.appendChild(el("h2", {}, t("console.title")));
  consoleCard.appendChild(el("p", { class: "hint" }, t("console.streamNote")));
  const consoleBody = el("div", { class: "console-body" });
  consoleBody.appendChild(el("p", { class: "muted" }, t("console.waiting")));
  consoleCard.appendChild(consoleBody);

  // ---- Results ----------------------------------------------------------
  const resultsCard = el("section", { class: "card", "aria-label": t("results.title") });
  resultsCard.appendChild(el("h2", {}, t("results.title")));
  const finalBadge = el("p", { class: "status-line", "aria-live": "polite" });
  const markFinalBtn = el("button", { class: "btn", type: "button" }, t("approval.requestFinal")) as HTMLButtonElement;
  markFinalBtn.disabled = true;
  markFinalBtn.addEventListener("click", async () => {
    if (!state.jobId) return;
    try {
      await ctx.client.createApproval({
        action: "finalize_result",
        jobId: state.jobId,
        target: `job ${state.jobId.slice(0, 8)}`,
        reason: "numbers verified against execution output",
      });
      state.approvalNote = t("approval.finalRequested");
      await refreshApprovals();
    } catch (err) {
      showRunError(err);
    }
  });
  const resultsBody = el("div", { class: "results-body" });
  resultsBody.appendChild(el("p", { class: "muted" }, t("results.empty")));
  resultsCard.append(finalBadge, markFinalBtn, resultsBody);

  function refreshFinalBadge(): void {
    if (!state.jobStatus || state.jobStatus.status !== "completed") {
      finalBadge.textContent = "";
      markFinalBtn.disabled = true;
      return;
    }
    finalBadge.textContent = state.finalApproved ? t("results.final") : t("results.draft");
    markFinalBtn.disabled = state.finalApproved;
  }

  function renderResults(): void {
    refreshFinalBadge();
    const status = state.jobStatus;
    if (!status || status.status !== "completed") {
      if (status?.status === "failed") {
        // Phase 17: a failed job may carry its result (non-zero exit,
        // timeout) — render stdout/stderr from it so the traceback
        // stays visible; without a result, show the error text.
        if (status.result) {
          renderConsole(status.result, consoleBody);
        } else {
          consoleBody.innerHTML = "";
          consoleBody.appendChild(el("p", { class: "error-text" }, status.error));
        }
      }
      return;
    }
    const result = status.result;
    renderConsole(result, consoleBody);
    resultsBody.innerHTML = "";
    const table = extractTable(result.stdout);
    if (table) {
      resultsBody.appendChild(el("h3", {}, t("results.table")));
      resultsBody.appendChild(renderTable(table.columns, table.rows));
    }
    if (result.artifacts.length === 0 && !table) {
      resultsBody.appendChild(el("p", { class: "muted" }, t("results.empty")));
    }
    for (const entry of result.artifacts) {
      void renderArtifact(
        resultsBody,
        entry,
        (sha) => ctx.client.downloadArtifact(sha),
        { download: t("results.download"), open: t("results.open") },
      ).then((cleanup) => state.artifactCleanups.push(cleanup));
    }
  }

  // Restore in-flight display if a job was already running before a tab switch.
  if (state.jobStatus?.status === "completed") renderResults();
  else if (state.jobId) statusLine.textContent = `running — ${state.jobId.slice(0, 8)}`;

  grid.append(wsCard, chatCard, activityCard, approvalCard, runCard, consoleCard, resultsCard);
  container.appendChild(grid);

  // Load approvals for this session (no-op on older servers).
  void refreshApprovals();

  // Keep the activity list fresh while on this tab.
  const refreshTimer = window.setInterval(() => refreshActivity(), 2000);
  // Stop the timer when the view is replaced.
  const observer = new MutationObserver(() => {
    if (!container.contains(grid)) {
      window.clearInterval(refreshTimer);
      observer.disconnect();
    }
  });
  observer.observe(container, { childList: true });
}
