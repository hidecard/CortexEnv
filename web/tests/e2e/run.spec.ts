// Run Python through the real UI: async job → poll/stream fallback →
// console + results render. The server runs in `trusted` mode for E2E,
// so execution is the in-process Python adapter.
import { expect, test } from "@playwright/test";
import { loginWithRetry, marker, runCode, runCodeToTerminal } from "./helpers";

test("runs Python and shows stdout in the console", async ({ page }) => {
  const m = marker();
  await loginWithRetry(page);
  const status = await runCode(page, `print("hello ${m}")`);
  expect(status).toMatch(/completed in /);
  await expect(page.locator(".console-body")).toContainText(`hello ${m}`);
  // A print-only run has no table/artifacts, so Results stays empty —
  // but the draft badge marks the completed run as not final yet.
  await expect(page.locator(".results-body")).toContainText("No results yet.");
  await expect(page.getByText("Draft — not final")).toBeVisible();
});

test("a run whose code raises reports the traceback in stderr", async ({ page }) => {
  const m = marker();
  await loginWithRetry(page);
  const status = await runCodeToTerminal(page, `raise ValueError("boom ${m}")`);
  // Phase 17: a non-zero exit is a "failed" job — the failure surfaces
  // as the exit code in the status line, and the traceback stays
  // visible in the console's stderr block (the failed shape keeps the
  // result).
  expect(status).toContain("failed");
  await expect(page.locator(".console-body")).toContainText(`boom ${m}`);
});

test("a run that exceeds its timeout reports failed", async ({ page }) => {
  await loginWithRetry(page);
  await page.locator("#run-timeout").fill("5");
  await page.locator("#run-timeout").press("Tab");
  const status = await runCodeToTerminal(page, "import time\ntime.sleep(30)");
  expect(status).toContain("failed");
  await expect(page.locator(".run-card .error-box")).toContainText(
    /took longer than its time limit/,
  );
});

test("rejects code the v1 contract refuses (empty code is a no-op)", async ({ page }) => {
  await loginWithRetry(page);
  // The Run button ignores empty code; nothing is submitted.
  await page.locator(".code-editor").fill("   ");
  await page.locator(".run-card .btn-primary").click();
  await expect(page.locator(".run-card .status-line")).toBeEmpty();
});

test("stop cancels a long-running job", async ({ page }) => {
  const m = marker();
  await loginWithRetry(page);
  await page.locator(".code-editor").fill(`import time\ntime.sleep(60)\nprint("${m}")`);
  await page.locator(".run-card .btn-primary").click();
  const status = page.locator(".run-card .status-line");
  await expect(status).toContainText("running", { timeout: 15_000 });
  const stopBtn = page.locator(".run-card").getByRole("button", { name: "Stop" });
  const errorBox = page.locator(".run-card .error-box");
  for (let attempt = 1; attempt <= 3; attempt++) {
    await stopBtn.click();
    try {
      // Immediate "Cancelled." from the click handler, or "failed —
      // execution was cancelled" once the next poll reports it.
      await expect(status).toContainText(/cancelled/i, { timeout: 15_000 });
      break;
    } catch {
      const errText = (await errorBox.textContent()) ?? "";
      if (errText.includes("Too many requests") && attempt < 3) {
        // The cancel POST itself was rate-limited; the job never stopped.
        await page.waitForTimeout(11_000);
        continue;
      }
      throw new Error(
        `stop did not cancel (attempt ${attempt}): ` +
          `status=${(await status.textContent()) ?? ""} error=${errText}`,
      );
    }
  }
  await expect(page.locator(".console-body")).not.toContainText(m);
});
