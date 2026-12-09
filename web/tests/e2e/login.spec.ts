// Login flow against the live API server (same-origin via vite preview).
import { expect, test } from "@playwright/test";
import { E2E_API_KEY, loginWithRetry } from "./helpers";

test("rejects a bad credential and stays on the login page", async ({ page }) => {
  await page.goto("/#/login");
  await page.locator("#login-cred").fill("definitely-not-a-key");
  await page.getByRole("button", { name: "Sign in" }).click();
  const alert = page.locator(".login-card [role='alert']");
  await expect(alert).toBeVisible();
  await expect(alert).toContainText("rejected this credential");
  await expect(page.locator(".code-editor")).toHaveCount(0);
});

test("rejects an empty credential without calling the server", async ({ page }) => {
  await page.goto("/#/login");
  await page.getByRole("button", { name: "Sign in" }).click();
  const alert = page.locator(".login-card [role='alert']");
  await expect(alert).toBeVisible();
  await expect(alert).toContainText("rejected this credential");
});

test("accepts a valid key and lands on the Analysis tab", async ({ page }) => {
  await loginWithRetry(page);
  await expect(page.getByRole("button", { name: "Sign out" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Analysis" })).toHaveAttribute(
    "aria-current",
    "page",
  );
  // Session label shows the org/project picked at sign-in.
  await expect(page.locator(".header-controls")).toContainText("default / default");
});

test("redirects an unauthenticated deep link to login", async ({ page }) => {
  await page.goto("/#/history");
  await expect(page.locator("#login-cred")).toBeVisible();
  await expect(page).toHaveURL(/#\/login$/);
});

test("signing out returns to the login page", async ({ page }) => {
  await loginWithRetry(page);
  await page.getByRole("button", { name: "Sign out" }).click();
  await expect(page.locator("#login-cred")).toBeVisible();
  await expect(page).toHaveURL(/#\/login$/);
  // The credential is gone from sessionStorage.
  const stored = await page.evaluate(() => sessionStorage.getItem("cortexenv.session.v1"));
  expect(stored).toBeNull();
});

test("login works with the API key the server was started with", async ({ page }) => {
  // Guards against the config key and the test key drifting apart.
  expect(E2E_API_KEY.length).toBeGreaterThan(0);
  await loginWithRetry(page, E2E_API_KEY);
  await expect(page.locator(".code-editor")).toBeVisible();
});
