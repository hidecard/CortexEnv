// Live WebSocket streaming (Phase 18, TODO 370/371): the browser now
// authenticates the WS upgrade with a ?token= query parameter, so on an
// authenticated server the run follows over a real WebSocket instead of
// falling back to polling.
//
// The tests prove the live path, not just the outcome: an init script
// wraps window.WebSocket before the app loads and records every socket
// the app opens plus every frame it receives. A run counts as streamed
// only when a frame carrying the terminal status arrived over a socket.
// The reconnect test closes the first socket once mid-run and asserts
// the app opens a second socket (the existing WS_RECONNECT_DELAYS_MS /
// MAX_WS_ATTEMPTS logic in web/src/api/stream.ts) and still reaches
// the terminal status.
import { expect, test } from "@playwright/test";
import { loginWithRetry, marker } from "./helpers";

declare global {
  interface Window {
    __cortexenvWs: { sockets: WebSocket[]; messages: string[] };
  }
}

async function installWsTracker(page: import("@playwright/test").Page): Promise<void> {
  await page.addInitScript(() => {
    const RealWS = window.WebSocket;
    const record = { sockets: [] as WebSocket[], messages: [] as string[] };
    (window as unknown as { __cortexenvWs: typeof record }).__cortexenvWs = record;
    class TrackingWS extends RealWS {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols);
        record.sockets.push(this);
        this.addEventListener("message", (event: MessageEvent) => {
          record.messages.push(String(event.data));
        });
      }
    }
    window.WebSocket = TrackingWS as typeof RealWS;
  });
}

async function wsMessages(page: import("@playwright/test").Page): Promise<string[]> {
  return page.evaluate(() => window.__cortexenvWs.messages.slice());
}

async function wsSocketCount(page: import("@playwright/test").Page): Promise<number> {
  return page.evaluate(() => window.__cortexenvWs.sockets.length);
}

test("a run streams its terminal status over a live WebSocket", async ({ page }) => {
  const m = marker();
  await installWsTracker(page);
  await loginWithRetry(page);
  await page.locator(".code-editor").fill(`import time\ntime.sleep(3)\nprint("hello ${m}")`);
  await page.locator(".run-card .btn-primary").click();
  const status = page.locator(".run-card .status-line");
  // While the job runs the status line names the live transport.
  await expect(status).toContainText("(websocket)", { timeout: 15_000 });
  await expect(status).toHaveText(/completed in /, { timeout: 30_000 });
  await expect(page.locator(".console-body")).toContainText(`hello ${m}`);
  // Discriminator vs the polling fallback: a frame carrying the
  // terminal status arrived over a WebSocket.
  const messages = await wsMessages(page);
  expect(
    messages.some((raw) => {
      try {
        return (JSON.parse(raw) as { status?: string }).status === "completed";
      } catch {
        return false;
      }
    }),
    `expected a completed frame over WS, got ${messages.length} frames`,
  ).toBe(true);
  // The socket URL carried the query token (browser WS cannot send
  // headers); only the parameter name is asserted, never the value.
  const socketUrl = await page.evaluate(() => window.__cortexenvWs.sockets[0]?.url ?? "");
  expect(socketUrl).toContain("/v1/stream?");
  expect(socketUrl).toContain("token=");
});

test("closing the socket once reconnects and still reaches the terminal status", async ({
  page,
}) => {
  const m = marker();
  await installWsTracker(page);
  await loginWithRetry(page);
  await page
    .locator(".code-editor")
    .fill(`import time\ntime.sleep(12)\nprint("reconnected ${m}")`);
  await page.locator(".run-card .btn-primary").click();
  const status = page.locator(".run-card .status-line");
  await expect(status).toContainText("(websocket)", { timeout: 15_000 });
  expect(await wsSocketCount(page)).toBe(1);
  // Drop the live socket once, mid-run: the app must reconnect
  // (WS_RECONNECT_DELAYS_MS) instead of silently falling back.
  await page.evaluate(() => window.__cortexenvWs.sockets[0]?.close());
  await page.waitForFunction(() => window.__cortexenvWs.sockets.length >= 2, null, {
    timeout: 15_000,
  });
  await expect(status).toHaveText(/completed in /, { timeout: 60_000 });
  await expect(page.locator(".console-body")).toContainText(`reconnected ${m}`);
  const messages = await wsMessages(page);
  expect(
    messages.some((raw) => {
      try {
        return (JSON.parse(raw) as { status?: string }).status === "completed";
      } catch {
        return false;
      }
    }),
    "expected a completed frame over WS after the reconnect",
  ).toBe(true);
});
