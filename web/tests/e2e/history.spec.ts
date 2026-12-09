// History: a run made on the server shows up in the UI, can be
// searched, inspected, and exported as JSON. The job is seeded via the
// API in beforeAll (one submit + poll) instead of a UI run per test,
// so the file stays inside the server's tight global rate limit
// (burst 20, 1 req / 10 s sustained — see docs/frontend-e2e.md).
import { expect, test } from "@playwright/test";
import { loginWithRetry, marker, seedCompletedJob } from "./helpers";

let sharedMarker = "";

test.beforeAll(async ({ request }) => {
  sharedMarker = marker("hist");
  await seedCompletedJob(request, `print("history ${sharedMarker}")`);
});

test("a completed run appears in history with its output", async ({ page }) => {
  await loginWithRetry(page);
  await page.goto("/#/history");
  const item = page.locator(".history-item", { hasText: sharedMarker });
  await expect(item).toBeVisible();
  await expect(item).toContainText("completed");
  await item.getByRole("button", { name: "View" }).click();
  await expect(item.locator(".history-detail")).toContainText(
    `history ${sharedMarker}`,
  );
});

test("search filters history by code", async ({ page }) => {
  await loginWithRetry(page);
  await page.goto("/#/history");
  const search = page.getByRole("searchbox", { name: "Search id, code, or error…" });
  await search.fill(sharedMarker);
  await expect(page.locator(".history-item", { hasText: sharedMarker })).toBeVisible();
  await search.fill("zzz-no-such-job-zzz");
  await expect(page.locator(".history-item")).toHaveCount(0);
  await expect(page.locator(".history-list")).toContainText("No executions yet.");
});

test("export downloads history JSON containing the run", async ({ page }) => {
  await loginWithRetry(page);
  await page.goto("/#/history");
  await expect(page.locator(".history-item", { hasText: sharedMarker })).toBeVisible();
  const downloadPromise = page.waitForEvent("download");
  await page.getByRole("button", { name: "Export history (JSON)" }).click();
  const download = await downloadPromise;
  expect(download.suggestedFilename()).toBe("cortexenv-history.json");
  const path = await download.path();
  const { readFile } = await import("node:fs/promises");
  const parsed: unknown = JSON.parse(await readFile(path as string, "utf-8"));
  expect(Array.isArray(parsed)).toBe(true);
  expect(JSON.stringify(parsed)).toContain(sharedMarker);
});

test("rerun from history prefills the code on the Analysis tab", async ({ page }) => {
  await loginWithRetry(page);
  await page.goto("/#/history");
  const item = page.locator(".history-item", { hasText: sharedMarker });
  await expect(item).toBeVisible();
  await item.getByRole("button", { name: "Rerun" }).click();
  await expect(page).toHaveURL(/#\/analysis$/);
  await expect(page.locator(".code-editor")).toHaveValue(
    `print("history ${sharedMarker}")`,
  );
});
