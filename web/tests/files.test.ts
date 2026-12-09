import { describe, expect, it } from "vitest";
import {
  kindForName,
  looksLikeParquet,
  parseCsv,
  parseJsonDataset,
  validateAndLoad,
} from "../src/data/files";

describe("parseCsv", () => {
  it("parses a header + rows", () => {
    const { columns, rows } = parseCsv("a,b\n1,2\n3,4\n");
    expect(columns).toEqual(["a", "b"]);
    expect(rows).toEqual([
      { a: "1", b: "2" },
      { a: "3", b: "4" },
    ]);
  });

  it("handles quoted commas and embedded newlines", () => {
    const { rows } = parseCsv('name,note\n"Smith, J","line1\nline2"\n');
    expect(rows[0]).toEqual({ name: "Smith, J", note: "line1\nline2" });
  });

  it("handles doubled quotes", () => {
    const { rows } = parseCsv('a\n"say ""hi"""\n');
    expect(rows[0]?.a).toBe('say "hi"');
  });

  it("rejects empty input", () => {
    expect(() => parseCsv("")).toThrow();
    expect(() => parseCsv("   \n")).toThrow();
  });
});

describe("parseJsonDataset", () => {
  it("parses an array of objects", () => {
    const { columns, rows } = parseJsonDataset('[{"a":1,"b":"x"},{"a":2,"b":"y"}]');
    expect(columns).toEqual(["a", "b"]);
    expect(rows).toEqual([
      { a: "1", b: "x" },
      { a: "2", b: "y" },
    ]);
  });

  it("accepts {data: [...]}", () => {
    const { rows } = parseJsonDataset('{"data":[{"a":1}]}');
    expect(rows).toHaveLength(1);
  });

  it("rejects non-object rows", () => {
    expect(() => parseJsonDataset("[1,2,3]")).toThrow();
    expect(() => parseJsonDataset("not json")).toThrow();
  });
});

describe("kindForName", () => {
  it("detects csv/json/parquet by extension, case-insensitive", () => {
    expect(kindForName("data.CSV")).toBe("csv");
    expect(kindForName("data.json")).toBe("json");
    expect(kindForName("data.parquet")).toBe("parquet");
    expect(kindForName("data.txt")).toBeNull();
    expect(kindForName("data")).toBeNull();
  });
});

describe("looksLikeParquet", () => {
  it("requires PAR1 at both ends", () => {
    const good = new Uint8Array([...new TextEncoder().encode("PAR1"), 1, 2, 3, ...new TextEncoder().encode("PAR1")]);
    expect(looksLikeParquet(good)).toBe(true);
    const bad = new TextEncoder().encode("PAR1xxxx");
    expect(looksLikeParquet(bad)).toBe(false);
    expect(looksLikeParquet(new Uint8Array([1, 2]))).toBe(false);
  });
});

describe("validateAndLoad", () => {
  it("loads a small CSV with preview", async () => {
    const file = new File(["a,b\n1,2\n3,4\n"], "data.csv", { type: "text/csv" });
    const result = await validateAndLoad(file);
    expect("dataset" in result).toBe(true);
    if ("dataset" in result) {
      expect(result.dataset.columns).toEqual(["a", "b"]);
      expect(result.dataset.rowCount).toBe(2);
      expect(result.dataset.embeddable).toBe(true);
    }
  });

  it("rejects unsupported types", async () => {
    const file = new File(["x"], "data.txt", { type: "text/plain" });
    const result = await validateAndLoad(file);
    expect(result).toEqual({ error: { kind: "bad_type", name: "data.txt" } });
  });

  it("rejects invalid JSON", async () => {
    const file = new File(["{bad"], "data.json", { type: "application/json" });
    const result = await validateAndLoad(file);
    expect(result).toEqual({ error: { kind: "bad_json", name: "data.json" } });
  });

  it("rejects a fake Parquet file", async () => {
    const file = new File(["not parquet at all"], "data.parquet", {
      type: "application/octet-stream",
    });
    const result = await validateAndLoad(file);
    expect(result).toEqual({ error: { kind: "bad_parquet", name: "data.parquet" } });
  });

  it("marks a Parquet file with PAR1 markers as stored-but-not-embeddable", async () => {
    const bytes = new Uint8Array([
      ...new TextEncoder().encode("PAR1"),
      0, 0, 0,
      ...new TextEncoder().encode("PAR1"),
    ]);
    const file = new File([bytes], "data.parquet", { type: "application/octet-stream" });
    const result = await validateAndLoad(file);
    expect("dataset" in result).toBe(true);
    if ("dataset" in result) {
      expect(result.dataset.kind).toBe("parquet");
      expect(result.dataset.embeddable).toBe(false);
      expect(result.dataset.note).toBe("parquet");
    }
  });
});
