// Rendering of execution results: stdout/stderr text, tabular data found
// in stdout (CSV block or JSON array of objects), and artifacts by media
// type (image/svg inline, HTML in a sandboxed iframe, PDF embedded,
// everything else as a download link). Artifact bytes are fetched through
// the API client and turned into blob URLs; nothing is rendered from an
// untrusted URL.

import type { ArtifactManifestEntry, ExecutionResult } from "../api/types";
import { escapeHtml } from "../utils/format";
import { parseCsv } from "../data/files";

export function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs: Record<string, string> = {},
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === "class") node.className = v;
    else node.setAttribute(k, v);
  }
  if (text !== undefined) node.textContent = text;
  return node;
}

/** Find a CSV table inside stdout: lines after a "--- table ---" marker, or a JSON array. */
export function extractTable(
  stdout: string,
): { columns: string[]; rows: Record<string, string>[] } | null {
  const marker = stdout.indexOf("--- table ---");
  if (marker >= 0) {
    const csvText = stdout.slice(marker + "--- table ---".length).trim();
    if (csvText) {
      try {
        const parsed = parseCsv(csvText);
        if (parsed.rows.length > 0) return parsed;
      } catch {
        // fall through to JSON detection
      }
    }
  }
  const trimmed = stdout.trim();
  if (trimmed.startsWith("[")) {
    try {
      const parsed: unknown = JSON.parse(trimmed);
      if (Array.isArray(parsed) && parsed.length > 0 && typeof parsed[0] === "object" && parsed[0] !== null) {
        const columns = Object.keys(parsed[0] as Record<string, unknown>);
        const rows = (parsed as Record<string, unknown>[]).map((item) => {
          const rec: Record<string, string> = {};
          for (const col of columns) {
            const v = item[col];
            rec[col] = v === null || v === undefined ? "" : String(v);
          }
          return rec;
        });
        return { columns, rows };
      }
    } catch {
      return null;
    }
  }
  return null;
}

export function renderTable(
  columns: string[],
  rows: Record<string, string>[],
  maxRows = 100,
): HTMLElement {
  const wrap = el("div", { class: "table-wrap" });
  const table = el("table", { class: "data-table" });
  const thead = el("thead");
  const headRow = el("tr");
  for (const col of columns) headRow.appendChild(el("th", {}, col));
  thead.appendChild(headRow);
  table.appendChild(thead);
  const tbody = el("tbody");
  for (const row of rows.slice(0, maxRows)) {
    const tr = el("tr");
    for (const col of columns) tr.appendChild(el("td", {}, row[col] ?? ""));
    tbody.appendChild(tr);
  }
  table.appendChild(tbody);
  wrap.appendChild(table);
  if (rows.length > maxRows) {
    wrap.appendChild(el("p", { class: "muted" }, `Showing first ${maxRows} of ${rows.length} rows.`));
  }
  return wrap;
}

export type ArtifactKind = "image" | "svg" | "html" | "pdf" | "text" | "other";

export function artifactKind(entry: ArtifactManifestEntry): ArtifactKind {
  const mt = entry.media_type.toLowerCase();
  if (mt === "image/svg+xml") return "svg";
  if (mt.startsWith("image/")) return "image";
  if (mt === "text/html") return "html";
  if (mt === "application/pdf") return "pdf";
  if (mt.startsWith("text/") || mt === "application/json") return "text";
  return "other";
}

/**
 * Render one artifact into a container. `fetchBlob` downloads the bytes
 * through the authenticated API client. Returns a cleanup function that
 * revokes the blob URL.
 */
export async function renderArtifact(
  container: HTMLElement,
  entry: ArtifactManifestEntry,
  fetchBlob: (sha256: string) => Promise<{ blob: Blob; mediaType: string }>,
  labels: { download: string; open: string },
): Promise<() => void> {
  const kind = artifactKind(entry);
  const card = el("div", { class: "artifact-card" });
  card.appendChild(el("h4", {}, entry.path));
  card.appendChild(
    el("p", { class: "muted" }, `${entry.media_type} · ${(entry.size_bytes / 1024).toFixed(1)} KB · sha256 ${entry.sha256.slice(0, 12)}…`),
  );
  const cleanups: (() => void)[] = [];
  try {
    const { blob } = await fetchBlob(entry.sha256);
    const url = URL.createObjectURL(blob);
    cleanups.push(() => URL.revokeObjectURL(url));
    if (kind === "image" || kind === "svg") {
      const img = el("img", { src: url, alt: entry.path, class: "artifact-image" });
      card.appendChild(img);
    } else if (kind === "html") {
      const frame = el("iframe", {
        src: url,
        class: "artifact-frame",
        sandbox: "",
        title: entry.path,
      });
      card.appendChild(frame);
    } else if (kind === "pdf") {
      const frame = el("iframe", { src: url, class: "artifact-frame", title: entry.path });
      card.appendChild(frame);
    } else if (kind === "text") {
      const text = await blob.text();
      const pre = el("pre", { class: "artifact-text" }, text.slice(0, 20000));
      card.appendChild(pre);
    }
    const dl = el("a", { href: url, download: entry.path, class: "btn btn-small" }, labels.download);
    card.appendChild(dl);
  } catch {
    card.appendChild(el("p", { class: "error-text" }, "Could not download this artifact."));
  }
  container.appendChild(card);
  return () => cleanups.forEach((fn) => fn());
}

export function renderConsole(result: ExecutionResult, container: HTMLElement): void {
  container.innerHTML = "";
  const stdout = el("div", { class: "console-block" });
  stdout.appendChild(el("h4", {}, "stdout"));
  stdout.appendChild(el("pre", { class: "console-pre" }, result.stdout || "(no output)"));
  const stderr = el("div", { class: "console-block" });
  stderr.appendChild(el("h4", {}, "stderr"));
  stderr.appendChild(el("pre", { class: "console-pre console-stderr" }, result.stderr || "(no errors)"));
  container.append(stdout, stderr);
}

/** Plain-HTML escaping helper for views that build strings. */
export { escapeHtml };
