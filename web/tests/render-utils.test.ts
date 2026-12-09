import { describe, expect, it } from "vitest";
import { extractTable, artifactKind } from "../src/analysis/render";
import { parseMetrics } from "../src/views/usage";
import { formatBytes, formatDurationMs, shortId } from "../src/utils/format";

describe("extractTable", () => {
  it("finds a CSV table after the --- table --- marker", () => {
    const stdout = "rows: 2\n--- table ---\ncategory,value\nNorth,10\nSouth,20\n";
    const table = extractTable(stdout);
    expect(table?.columns).toEqual(["category", "value"]);
    expect(table?.rows).toEqual([
      { category: "North", value: "10" },
      { category: "South", value: "20" },
    ]);
  });

  it("parses a JSON array of objects", () => {
    const table = extractTable('[{"a":1,"b":"x"},{"a":2,"b":"y"}]');
    expect(table?.columns).toEqual(["a", "b"]);
    expect(table?.rows[1]).toEqual({ a: "2", b: "y" });
  });

  it("returns null for plain text output", () => {
    expect(extractTable("hello\nworld\n")).toBeNull();
  });
});

describe("artifactKind", () => {
  it("classifies by media type", () => {
    const entry = (media_type: string) => ({
      path: "x",
      media_type,
      size_bytes: 1,
      sha256: "a".repeat(64),
    });
    expect(artifactKind(entry("image/png"))).toBe("image");
    expect(artifactKind(entry("image/svg+xml"))).toBe("svg");
    expect(artifactKind(entry("text/html"))).toBe("html");
    expect(artifactKind(entry("application/pdf"))).toBe("pdf");
    expect(artifactKind(entry("text/csv"))).toBe("text");
    expect(artifactKind(entry("application/octet-stream"))).toBe("other");
  });
});

describe("parseMetrics", () => {
  it("parses Prometheus text, skipping comments", () => {
    const text = [
      "# HELP cortexenv_jobs_stored Jobs currently stored.",
      "# TYPE cortexenv_jobs_stored gauge",
      "cortexenv_jobs_stored 7",
      "cortexenv_queue_depth 2",
      "cortexenv_executions_timed_out_total 3",
      "",
    ].join("\n");
    expect(parseMetrics(text)).toEqual({
      cortexenv_jobs_stored: 7,
      cortexenv_queue_depth: 2,
      cortexenv_executions_timed_out_total: 3,
    });
  });

  it("returns empty for empty input", () => {
    expect(parseMetrics("")).toEqual({});
  });
});

describe("format helpers", () => {
  it("formatBytes", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(1536)).toBe("1.5 KB");
    expect(formatBytes(2 * 1024 * 1024)).toBe("2.0 MB");
  });

  it("formatDurationMs", () => {
    expect(formatDurationMs(500)).toBe("500 ms");
    expect(formatDurationMs(1500)).toBe("1.5 s");
    expect(formatDurationMs(null)).toBe("—");
  });

  it("shortId", () => {
    expect(shortId("12345678-aaaa-bbbb")).toBe("12345678");
  });
});
