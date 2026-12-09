// Usage dashboard: server metrics + the account's own jobs by state.
// The completed job is seeded via the API in beforeAll (see
// docs/frontend-e2e.md for why the file avoids a UI run per test).
import { expect, test } from "@playwright/test";
import { loginWithRetry, marker, seedCompletedJob } from "./helpers";

test.beforeAll(async ({ request }) => {
  await seedCompletedJob(request, `print("usage ${marker("use")}")`);
});

test("shows the completed run in jobs-by-state", async ({ page }) => {
  await loginWithRetry(page);
  await page.goto("/#/usage");
  await expect(page.getByRole("heading", { name: "Usage and quota" })).toBeVisible();
  // The account's own history counts are rendered per state.
  const completedCard = page.locator(".metric-card", { hasText: "completed" });
  await expect(completedCard).toBeVisible();
  const value = await completedCard.locator(".metric-value").textContent();
  expect(Number(value)).toBeGreaterThanOrEqual(1);
});

test("server metrics panel renders (this key has the Operator role)", async ({ page }) => {
  await loginWithRetry(page);
  await page.goto("/#/usage");
  // GET /metrics returns 200 for the E2E key, so the metric cards render
  // and the 403 fallback note must not appear anywhere on the page.
  await expect(page.locator(".metrics-grid .metric-card").first()).toBeVisible();
  await expect(page.locator("#view")).not.toContainText(
    "not available to this account",
  );
});
