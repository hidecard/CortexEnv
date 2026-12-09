// Browser upload flow: file input → client-side parse → workspace
// list + preview table (TODO 370). Upload itself needs no server
// round-trip — the dataset is parsed locally (see
// web/src/data/files.ts) and embedded into generated code at run time;
// login is still required to reach the analysis view.
import { expect, test } from "@playwright/test";
import { loginWithRetry, marker } from "./helpers";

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
