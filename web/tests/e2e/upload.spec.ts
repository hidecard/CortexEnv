// Browser upload flow: file input → client-side parse → workspace
// list + preview table (TODO 370). CSV/JSON upload needs no server
// round-trip — the dataset is parsed locally (see
// web/src/data/files.ts) and embedded into generated code at run time.
// Parquet is the exception: it is validated locally, then analysed by
// the server (POST /v1/datasets/analyze, Phase 19) for its columns,
// row count and preview rows. Login is still required to reach the
// analysis view.
import { expect, test } from "@playwright/test";
import { fileURLToPath } from "node:url";
import { loginWithRetry, marker } from "./helpers";

const sampleParquet = fileURLToPath(
  new URL("./fixtures/sample.parquet", import.meta.url),
);

const csv = (m: string) => `name,score\nada,91\nbob,84\n${m},77\n`;

const json = (m: string) =>
  JSON.stringify([
    { city: "yangon", sales: 120 },
    { city: "mandalay", sales: 95 },
    { city: m, sales: 40 },
  ]);

test("csv upload appears in the workspace with counts and a preview table", async ({
  page,
}) => {
  const m = marker();
  await loginWithRetry(page);
  await page
    .locator('input[type="file"]')
    .setInputFiles({
      name: `sales-${m}.csv`,
      mimeType: "text/csv",
      buffer: Buffer.from(csv(m)),
    });
  const item = page.locator(".file-list .file-item", {
    hasText: `sales-${m}.csv`,
  });
  await expect(item).toContainText("csv");
  // 3 data rows, 2 columns (header excluded from the row count).
  await expect(item).toContainText("3");
  await expect(item).toContainText("2");
  const preview = page.locator(".file-list .preview");
  await expect(preview).toContainText("name");
  await expect(preview).toContainText("score");
  await expect(preview).toContainText("ada");
  await expect(preview).toContainText(m);
});

test("parquet upload is analysed by the server and shows columns and a preview", async ({
  page,
}) => {
  await loginWithRetry(page);
  await page
    .locator('input[type="file"]')
    .setInputFiles(sampleParquet);
  const item = page.locator(".file-list .file-item", {
    hasText: "sample.parquet",
  });
  // Server analysis fills in the row count (3) and column count (4)
  // that the local Parquet validator cannot provide.
  await expect(item).toContainText("parquet");
  await expect(item).toContainText("3");
  await expect(item).toContainText("4");
  const preview = page.locator(".file-list .preview");
  await expect(preview).toContainText("id");
  await expect(preview).toContainText("name");
  await expect(preview).toContainText("score");
  await expect(preview).toContainText("amy");
  await expect(preview).toContainText("9.5");
});

test("json upload appears in the workspace with a preview", async ({ page }) => {
  const m = marker();
  await loginWithRetry(page);
  await page
    .locator('input[type="file"]')
    .setInputFiles({
      name: `cities-${m}.json`,
      mimeType: "application/json",
      buffer: Buffer.from(json(m)),
    });
  const item = page.locator(".file-list .file-item", {
    hasText: `cities-${m}.json`,
  });
  await expect(item).toContainText("json");
  await expect(item).toContainText("3");
  await expect(item).toContainText("2");
  await expect(page.locator(".file-list .preview")).toContainText("yangon");
});

test("a bad file type is rejected with an error, and remove clears the file", async ({
  page,
}) => {
  const m = marker();
  await loginWithRetry(page);
  // .txt is not an accepted dataset type.
  await page
    .locator('input[type="file"]')
    .setInputFiles({
      name: `notes-${m}.txt`,
      mimeType: "text/plain",
      buffer: Buffer.from("hello\n"),
    });
  await expect(
    page.locator(".error-text", { hasText: `notes-${m}.txt` }),
  ).toBeVisible();
  // A file with the .parquet extension but without PAR1 magic bytes.
  await page
    .locator('input[type="file"]')
    .setInputFiles({
      name: `fake-${m}.parquet`,
      mimeType: "application/octet-stream",
      buffer: Buffer.from("not parquet at all"),
    });
  await expect(
    page.locator(".error-text", { hasText: `fake-${m}.parquet` }),
  ).toBeVisible();

  // A good upload can be removed again.
  await page
    .locator('input[type="file"]')
    .setInputFiles({
      name: `ok-${m}.csv`,
      mimeType: "text/csv",
      buffer: Buffer.from(csv(m)),
    });
  const item = page.locator(".file-list .file-item", { hasText: `ok-${m}.csv` });
  await expect(item).toBeVisible();
  await item.locator("button", { hasText: "Remove" }).click();
  await expect(item).toHaveCount(0);
});
