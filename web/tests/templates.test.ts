import { describe, expect, it } from "vitest";
import { artifactsForCode, composeAnalysis, detectIntents } from "../src/analysis/templates";
import type { DatasetFile } from "../src/data/files";

function csvDataset(overrides: Partial<DatasetFile> = {}): DatasetFile {
  const text = "region,sales\nNorth,10\nSouth,20\n";
  return {
    name: "sales.csv",
    kind: "csv",
    size: text.length,
    mediaType: "text/csv",
    bytes: new TextEncoder().encode(text),
    columns: ["region", "sales"],
    rowCount: 2,
    previewRows: [
      { region: "North", sales: "10" },
      { region: "South", sales: "20" },
    ],
    embeddable: true,
    note: null,
    ...overrides,
  };
}

describe("detectIntents", () => {
  it("detects summary, group_by, chart_bar", () => {
    expect(detectIntents("Summarise sales by region and show a bar chart")).toEqual(
      expect.arrayContaining(["summary", "group_by", "chart_bar"]),
    );
  });

  it("detects correlation and top_n", () => {
    const intents = detectIntents("What is the correlation? Show the top 5.");
    expect(intents).toEqual(expect.arrayContaining(["correlation", "top_n"]));
  });

  it("returns empty for a plain question", () => {
    expect(detectIntents("hello")).toEqual([]);
  });
});

describe("composeAnalysis", () => {
  it("generates stdlib-only Python embedding the dataset", () => {
    const { code, warnings } = composeAnalysis("Summarise sales by region", csvDataset());
    expect(warnings).toEqual([]);
    expect(code).toContain("import base64, csv, io, json, math, statistics");
    expect(code.includes("pandas")).toBe(false);
    expect(code).toContain("DATA_B64");
    expect(code).toContain("sales");
    expect(code).toContain("region");
    // The embedded payload round-trips to the original CSV.
    const b64 = /DATA_B64 = "([^"]+)"/.exec(code)?.[1] as string;
    expect(Buffer.from(b64, "base64").toString("utf-8")).toContain("region,sales");
  });

  it("adds a chart section when asked", () => {
    const { code } = composeAnalysis("show a bar chart of sales by region", csvDataset());
    expect(code).toContain("chart.svg");
    expect(artifactsForCode(code)).toEqual([{ path: "chart.svg", media_type: "image/svg+xml" }]);
  });

  it("refuses Parquet with a warning and no code", () => {
    const ds = csvDataset({
      name: "data.parquet",
      kind: "parquet",
      columns: [],
      previewRows: [],
      rowCount: null,
      embeddable: false,
      note: "parquet",
    });
    const { code, warnings } = composeAnalysis("summarise this", ds);
    expect(code).toBe("");
    expect(warnings).toContain("parquet_unavailable");
  });

  it("refuses files too large to embed", () => {
    const ds = csvDataset({ embeddable: false, note: "embed_too_big" });
    const { code, warnings } = composeAnalysis("summarise this", ds);
    expect(code).toBe("");
    expect(warnings).toContain("embed_too_big");
  });
});

describe("artifactsForCode", () => {
  it("returns no artifacts for plain code", () => {
    expect(artifactsForCode("print(1)")).toEqual([]);
  });
});
