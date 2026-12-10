// Client-side dataset handling: type/size validation, CSV + JSON parsing
// for preview and column detection, and Parquet magic-byte validation.
// File bytes leave the browser in two cases: as part of a generated
// analysis run (small CSV/JSON embedded inline — see
// analysis/templates.ts), as an explicit artifact upload to a job, or
// to the server's Parquet analysis endpoint (`POST /v1/datasets/analyze`,
// Phase 19 — the bytes are analysed in memory and never persisted).
//
// Limits:
// - MAX_UPLOAD_BYTES 10 MiB: matches the server artifact cap
//   (MAX_ARTIFACT_BYTES in crates/sandbox-api/src/durable.rs).
// - MAX_EMBED_BYTES 256 KiB: largest dataset embedded inline in generated
//   Python code. The v1 contract has no dataset-upload/mount endpoint, so
//   bigger files stay workspace-local until the backend adds one.

export const MAX_UPLOAD_BYTES = 10 * 1024 * 1024;
export const MAX_EMBED_BYTES = 256 * 1024;

export type DatasetKind = "csv" | "json" | "parquet";

export interface DatasetFile {
  name: string;
  kind: DatasetKind;
  size: number;
  mediaType: string;
  /** Raw bytes, kept in memory only (never persisted). */
  bytes: Uint8Array;
  /** Parsed preview, when the format allows it. */
  columns: string[];
  rowCount: number | null;
  previewRows: Record<string, string>[];
  /** True when the file is small enough to embed in a generated run. */
  embeddable: boolean;
  note: string | null;
}

export type ValidationError =
  | { kind: "too_big"; name: string }
  | { kind: "bad_type"; name: string }
  | { kind: "bad_parquet"; name: string }
  | { kind: "bad_csv"; name: string }
  | { kind: "bad_json"; name: string };

export function kindForName(name: string): DatasetKind | null {
  const lower = name.toLowerCase();
  if (lower.endsWith(".csv")) return "csv";
  if (lower.endsWith(".json")) return "json";
  if (lower.endsWith(".parquet")) return "parquet";
  return null;
}

export function mediaTypeFor(kind: DatasetKind): string {
  switch (kind) {
    case "csv":
      return "text/csv";
    case "json":
      return "application/json";
    case "parquet":
      return "application/vnd.apache.parquet";
  }
}

/** Minimal RFC-4180-ish CSV parser (quoted fields, embedded commas/newlines). */
export function parseCsv(text: string): { columns: string[]; rows: Record<string, string>[] } {
  const rows: string[][] = [];
  let field = "";
  let row: string[] = [];
  let inQuotes = false;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i] as string;
    if (inQuotes) {
      if (ch === '"') {
        if (text[i + 1] === '"') {
          field += '"';
          i++;
        } else {
          inQuotes = false;
        }
      } else {
        field += ch;
      }
    } else if (ch === '"') {
      inQuotes = true;
    } else if (ch === ",") {
      row.push(field);
      field = "";
    } else if (ch === "\n" || ch === "\r") {
      if (ch === "\r" && text[i + 1] === "\n") i++;
      row.push(field);
      field = "";
      rows.push(row);
      row = [];
    } else {
      field += ch;
    }
  }
  if (field.length > 0 || row.length > 0) {
    row.push(field);
    rows.push(row);
  }
  const nonEmpty = rows.filter((r) => r.some((c) => c.trim() !== ""));
  if (nonEmpty.length === 0) throw new Error("empty csv");
  const header = (nonEmpty[0] as string[]).map((c) => c.trim());
  if (header.length === 0 || header.every((c) => c === "")) throw new Error("no header");
  const out: Record<string, string>[] = [];
  for (const r of nonEmpty.slice(1)) {
    const rec: Record<string, string> = {};
    header.forEach((col, idx) => {
      rec[col] = r[idx] ?? "";
    });
    out.push(rec);
  }
  return { columns: header, rows: out };
}

export function parseJsonDataset(text: string): { columns: string[]; rows: Record<string, string>[] } {
  const parsed: unknown = JSON.parse(text);
  const arr = Array.isArray(parsed) ? parsed : (parsed as Record<string, unknown>)?.data;
  if (!Array.isArray(arr) || arr.length === 0) {
    throw new Error("json must be a non-empty array of objects (or {data: [...]})");
  }
  const first = arr[0] as unknown;
  if (!first || typeof first !== "object" || Array.isArray(first)) {
    throw new Error("json rows must be objects");
  }
  const columns = Object.keys(first as Record<string, unknown>);
  const rows = (arr as Record<string, unknown>[]).map((item) => {
    const rec: Record<string, string> = {};
    for (const col of columns) {
      const v = item[col];
      rec[col] = v === null || v === undefined ? "" : String(v);
    }
    return rec;
  });
  return { columns, rows };
}

/** Parquet files start and end with the magic bytes "PAR1". */
export function looksLikeParquet(bytes: Uint8Array): boolean {
  if (bytes.length < 8) return false;
  const head = String.fromCharCode(bytes[0] as number, bytes[1] as number, bytes[2] as number, bytes[3] as number);
  const tail = String.fromCharCode(
    bytes[bytes.length - 4] as number,
    bytes[bytes.length - 3] as number,
    bytes[bytes.length - 2] as number,
    bytes[bytes.length - 1] as number,
  );
  return head === "PAR1" && tail === "PAR1";
}

export async function validateAndLoad(
  file: File,
): Promise<{ dataset: DatasetFile } | { error: ValidationError }> {
  const kind = kindForName(file.name);
  if (!kind) return { error: { kind: "bad_type", name: file.name } };
  if (file.size > MAX_UPLOAD_BYTES) return { error: { kind: "too_big", name: file.name } };

  const buffer = new Uint8Array(await file.arrayBuffer());
  const embeddable = file.size <= MAX_EMBED_BYTES;

  if (kind === "parquet") {
    if (!looksLikeParquet(buffer)) return { error: { kind: "bad_parquet", name: file.name } };
    return {
      dataset: {
        name: file.name,
        kind,
        size: file.size,
        mediaType: mediaTypeFor(kind),
        bytes: buffer,
        columns: [],
        rowCount: null,
        previewRows: [],
        embeddable: false,
        note: "parquet",
      },
    };
  }

  const text = new TextDecoder("utf-8", { fatal: false }).decode(buffer);
  try {
    const parsed = kind === "csv" ? parseCsv(text) : parseJsonDataset(text);
    return {
      dataset: {
        name: file.name,
        kind,
        size: file.size,
        mediaType: mediaTypeFor(kind),
        bytes: buffer,
        columns: parsed.columns,
        rowCount: parsed.rows.length,
        previewRows: parsed.rows.slice(0, 5),
        embeddable,
        note: embeddable ? null : "embed_too_big",
      },
    };
  } catch {
    return { error: { kind: kind === "csv" ? "bad_csv" : "bad_json", name: file.name } };
  }
}

/** Base64 for embedding a small dataset into generated Python code. */
export function toBase64(bytes: Uint8Array): string {
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}
