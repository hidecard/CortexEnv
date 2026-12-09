// Natural-language → Python composer (template-based).
//
// There is NO live AI-agent endpoint on the server (the sandbox-agent
// ReAct loop is a library, not an HTTP endpoint; agent guardrails are
// Phase 9). So the chat composes editable Python from the user's question
// using the uploaded dataset's real columns and a small intent detector.
// The UI labels this honestly and the user reviews the code before it
// runs. Generated code uses only the Python standard library, because
// the runtime has no allowlisted-package profile yet (Phase 3 remainder):
// no pandas/numpy/matplotlib is assumed.
//
// How data reaches the run: the v1 contract has no dataset upload/mount,
// so small CSV/JSON files (<= 256 KiB) are embedded base64 in the
// generated code, which writes the file into the execution workspace
// before analysing it. Larger files and Parquet cannot be embedded and
// are refused at compose time with a plain-language note.

import { toBase64 } from "../data/files";
import type { DatasetFile } from "../data/files";

export interface ComposeResult {
  code: string;
  intents: string[];
  warnings: string[];
}

type Intent =
  | "summary"
  | "describe"
  | "group_by"
  | "top_n"
  | "chart_bar"
  | "chart_line"
  | "correlation"
  | "filter";

const INTENT_PATTERNS: { intent: Intent; re: RegExp }[] = [
  { intent: "summary", re: /\b(summar|overview|total|count|average|mean)/i },
  { intent: "describe", re: /\b(describe|distribution|stats|statistics|range|min|max)/i },
  { intent: "group_by", re: /\b(group by|by |per |breakdown|split by)/i },
  { intent: "top_n", re: /\b(top|biggest|largest|highest|most|rank)/i },
  { intent: "chart_bar", re: /\b(bar chart|bar graph|chart|plot|graph|visualis|visualiz)/i },
  { intent: "chart_line", re: /\b(line chart|trend|over time|time series)/i },
  { intent: "correlation", re: /\b(correlat|relationship|related)/i },
  { intent: "filter", re: /\b(filter|where|only|show .* (with|where))/i },
];

export function detectIntents(prompt: string): Intent[] {
  const found: Intent[] = [];
  for (const { intent, re } of INTENT_PATTERNS) {
    if (re.test(prompt) && !found.includes(intent)) found.push(intent);
  }
  return found;
}

/** Best-effort numeric column guess: first column whose preview values parse as numbers. */
export function guessNumericColumn(ds: DatasetFile): string | null {
  for (const col of ds.columns) {
    const values = ds.previewRows.map((r) => r[col] ?? "").filter((v) => v !== "");
    if (values.length > 0 && values.every((v) => Number.isFinite(Number(v)))) return col;
  }
  return null;
}

/** Best-effort categorical column guess: first non-numeric column. */
export function guessCategoryColumn(ds: DatasetFile): string | null {
  for (const col of ds.columns) {
    const values = ds.previewRows.map((r) => r[col] ?? "").filter((v) => v !== "");
    if (values.length > 0 && !values.every((v) => Number.isFinite(Number(v)))) return col;
  }
  return null;
}

function pyStr(s: string): string {
  return JSON.stringify(s);
}

export function composeAnalysis(prompt: string, ds: DatasetFile): ComposeResult {
  const warnings: string[] = [];
  const intents = detectIntents(prompt);
  if (ds.kind === "parquet") {
    return {
      code: "",
      intents,
      warnings: [
        "parquet_unavailable",
      ],
    };
  }
  if (!ds.embeddable) {
    return { code: "", intents, warnings: ["embed_too_big"] };
  }

  const b64 = toBase64(ds.bytes);
  const numeric = guessNumericColumn(ds) ?? ds.columns[0] ?? "value";
  const category = guessCategoryColumn(ds) ?? ds.columns[0] ?? "category";
  const topN = /top\s+(\d+)/i.exec(prompt)?.[1] ?? "10";
  const wantsChart = intents.includes("chart_bar") || intents.includes("chart_line");
  const wantsGroup = intents.includes("group_by") || intents.includes("top_n");
  const wantsCorr = intents.includes("correlation");

  const lines: string[] = [];
  lines.push(`# Generated from your question: ${JSON.stringify(prompt)}`);
  lines.push(`# Dataset: ${ds.name} (${ds.rowCount ?? "?"} rows, ${ds.columns.length} columns)`);
  lines.push(`# Review and edit before running. Stdlib only — no extra packages assumed.`);
  lines.push(`import base64, csv, io, json, math, statistics`);
  lines.push(``);
  lines.push(`DATA_B64 = ${pyStr(b64)}`);
  lines.push(`DATA_NAME = ${pyStr(ds.name)}`);
  lines.push(``);
  lines.push(`raw = base64.b64decode(DATA_B64)`);
  if (ds.kind === "csv") {
    lines.push(`rows = list(csv.DictReader(io.StringIO(raw.decode("utf-8", "replace"))))`);
  } else {
    lines.push(`data = json.loads(raw.decode("utf-8", "replace"))`);
    lines.push(`rows = data if isinstance(data, list) else data.get("data", [])`);
  }
  lines.push(`print(f"rows: {len(rows)}")`);
  lines.push(`print(f"columns: {list(rows[0].keys()) if rows else []}")`);
  lines.push(``);
  lines.push(`def num(value):`);
  lines.push(`    try:`);
  lines.push(`        return float(value)`);
  lines.push(`    except (TypeError, ValueError):`);
  lines.push(`        return None`);
  lines.push(``);
  if (intents.includes("summary") || intents.includes("describe") || intents.length === 0) {
    lines.push(`# --- Summary ---`);
    lines.push(`values = [v for v in (num(r.get(${pyStr(numeric)})) for r in rows) if v is not None]`);
    lines.push(`if values:`);
    lines.push(`    print(f"${numeric}: n={len(values)} min={min(values)} max={max(values)} mean={statistics.fmean(values):.2f} median={statistics.median(values):.2f}")`);
    lines.push(`else:`);
    lines.push(`    print(f"No numeric values found in column ${pyStr(numeric)}")`);
    lines.push(``);
  }
  if (wantsGroup) {
    lines.push(`# --- Grouped totals ---`);
    lines.push(`groups = {}`);
    lines.push(`for r in rows:`);
    lines.push(`    key = str(r.get(${pyStr(category)}, "")) or "(blank)"`);
    lines.push(`    v = num(r.get(${pyStr(numeric)})) or 0.0`);
    lines.push(`    groups[key] = groups.get(key, 0.0) + v`);
    lines.push(`ranked = sorted(groups.items(), key=lambda kv: kv[1], reverse=True)`);
    lines.push(`for key, total in ranked[:${topN}]:`);
    lines.push(`    print(f"{key}: {total}")`);
    lines.push(`print("--- table ---")`);
    lines.push(`print("category,value")`);
    lines.push(`for key, total in ranked:`);
    lines.push(`    print(f"{key},{total}")`);
    lines.push(``);
  }
  if (wantsCorr) {
    lines.push(`# --- Correlation (first two numeric columns) ---`);
    lines.push(`numeric_cols = []`);
    lines.push(`if rows:`);
    lines.push(`    for col in rows[0].keys():`);
    lines.push(`        vals = [num(r.get(col)) for r in rows]`);
    lines.push(`        if all(v is not None for v in vals):`);
    lines.push(`            numeric_cols.append(col)`);
    lines.push(`def corr(xs, ys):`);
    lines.push(`    mx, my = statistics.fmean(xs), statistics.fmean(ys)`);
    lines.push(`    num_ = sum((x - mx) * (y - my) for x, y in zip(xs, ys))`);
    lines.push(`    den = math.sqrt(sum((x - mx) ** 2 for x in xs) * sum((y - my) ** 2 for y in ys))`);
    lines.push(`    return num_ / den if den else 0.0`);
    lines.push(`for i, a in enumerate(numeric_cols):`);
    lines.push(`    for b in numeric_cols[i + 1:]:`);
    lines.push(`        xs = [num(r.get(a)) for r in rows]`);
    lines.push(`        ys = [num(r.get(b)) for r in rows]`);
    lines.push(`        print(f"corr({a}, {b}) = {corr(xs, ys):.3f}")`);
    lines.push(``);
  }
  if (wantsChart) {
    lines.push(`# --- Simple bar chart as SVG (no matplotlib needed) ---`);
    lines.push(`chart_groups = {}`);
    lines.push(`for r in rows:`);
    lines.push(`    key = str(r.get(${pyStr(category)}, "")) or "(blank)"`);
    lines.push(`    chart_groups[key] = chart_groups.get(key, 0.0) + (num(r.get(${pyStr(numeric)})) or 0.0)`);
    lines.push(`items = sorted(chart_groups.items(), key=lambda kv: kv[1], reverse=True)[:10]`);
    lines.push(`top = max((v for _, v in items), default=1) or 1`);
    lines.push(`bars = ""`);
    lines.push(`for i, (key, val) in enumerate(items):`);
    lines.push(`    w = 420 * val / top`);
    lines.push(`    y = 20 + i * 28`);
    lines.push(`    bars += f'<text x="0" y="{y + 12}" font-size="12">{key[:24]}</text><rect x="130" y="{y}" width="{w:.0f}" height="18" fill="#2563eb"/><text x="{135 + w:.0f}" y="{y + 12}" font-size="12">{val:.0f}</text>'`);
    lines.push(`svg = f'<svg xmlns="http://www.w3.org/2000/svg" width="640" height="{20 + len(items) * 28}" font-family="sans-serif">{bars}</svg>'`);
    lines.push(`open("chart.svg", "w").write(svg)`);
    lines.push(`print("chart.svg written")`);
    lines.push(``);
  }
  lines.push(`print("done")`);
  return { code: lines.join("\n"), intents: intents as string[], warnings };
}

/** Artifacts the generated code may produce, for the run request. */
export function artifactsForCode(code: string): { path: string; media_type: string }[] {
  const out: { path: string; media_type: string }[] = [];
  if (code.includes('"chart.svg"') || code.includes("'chart.svg'")) {
    out.push({ path: "chart.svg", media_type: "image/svg+xml" });
  }
  return out;
}
