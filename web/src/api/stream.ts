// Live job following: WebSocket /v1/stream with polling fallback.
//
// The server stream sends the JobStatus JSON snapshot every 100 ms until
// the job is terminal — it does NOT send incremental stdout/stderr, so
// output appears when the run finishes.
//
// Auth (Phase 18): the client appends its credential as a `?token=`
// query parameter (see `CortexEnvClient.streamUrl`): a browser
// WebSocket cannot send custom headers, so the server accepts the same
// API-key/JWT credential in the query string and validates it through
// the same path as header auth. The server never logs the query string
// (request log records the path only), but the token is in the URL —
// it can appear in browser history and in proxy logs, which is the
// accepted trade-off for a live stream on an authenticated server.
// When the upgrade is still rejected (bad credential, wrong job owner)
// this module falls back to polling GET /v1/executions/:id once a second.

import type { CortexEnvClient } from "./client";
import type { JobStatus } from "./types";

export interface FollowHandle {
  stop(): void;
}

export interface FollowCallbacks {
  onStatus(status: JobStatus): void;
  onError(error: Error): void;
  /** Called when the transport switches (e.g. "websocket" -> "polling"). */
  onTransport?(transport: "websocket" | "polling"): void;
}

const POLL_INTERVAL_MS = 1000;
const WS_RECONNECT_DELAYS_MS = [500, 1000, 2000, 5000];
const MAX_WS_ATTEMPTS = 4;

export function followJob(
  client: CortexEnvClient,
  jobId: string,
  cb: FollowCallbacks,
): FollowHandle {
  let stopped = false;
  let ws: WebSocket | null = null;
  let pollTimer: number | null = null;
  let wsAttempts = 0;
  let finished = false;

  function finish(status: JobStatus): void {
    if (finished) return;
    finished = true;
    stopTransports();
    cb.onStatus(status);
  }

  function stopTransports(): void {
    if (ws) {
      try {
        ws.close();
      } catch {
        // ignore
      }
      ws = null;
    }
    if (pollTimer !== null) {
      window.clearInterval(pollTimer);
      pollTimer = null;
    }
  }

  function handleStatus(status: JobStatus): void {
    if (status.status === "running") {
      cb.onStatus(status);
      return;
    }
    finish(status);
  }

  async function pollOnce(): Promise<void> {
    if (stopped || finished) return;
    try {
      const status = await client.getExecution(jobId);
      handleStatus(status);
    } catch (err) {
      if (err instanceof Error && (err as { status?: number }).status === 404) {
        finish({ status: "failed", error: "execution not found" });
      }
      // Transient poll errors are swallowed; the next tick retries.
    }
  }

  function startPolling(): void {
    if (pollTimer !== null || stopped || finished) return;
    cb.onTransport?.("polling");
    void pollOnce();
    pollTimer = window.setInterval(() => void pollOnce(), POLL_INTERVAL_MS);
  }

  function connectWs(): void {
    if (stopped || finished) return;
    wsAttempts += 1;
    let socket: WebSocket;
    try {
      socket = new WebSocket(client.streamUrl(jobId));
    } catch {
      startPolling();
      return;
    }
    ws = socket;
    cb.onTransport?.("websocket");
    socket.onmessage = (event: MessageEvent) => {
      try {
        const parsed: unknown = JSON.parse(String(event.data));
        if (parsed && typeof parsed === "object" && "status" in parsed) {
          handleStatus(parsed as JobStatus);
        }
      } catch {
        // Ignore malformed frames; polling will correct the state.
      }
    };
    socket.onerror = () => {
      // A 401 upgrade rejection surfaces here as an error with no detail.
      // Fall through to close handling.
    };
    socket.onclose = () => {
      ws = null;
      if (stopped || finished) return;
      if (wsAttempts < MAX_WS_ATTEMPTS) {
        const delay = WS_RECONNECT_DELAYS_MS[Math.min(wsAttempts - 1, WS_RECONNECT_DELAYS_MS.length - 1)] as number;
        window.setTimeout(() => {
          if (!stopped && !finished) connectWs();
        }, delay);
      } else {
        startPolling();
      }
    };
  }

  connectWs();

  return {
    stop(): void {
      stopped = true;
      stopTransports();
    },
  };
}
