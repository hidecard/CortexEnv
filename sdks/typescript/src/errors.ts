// Error mapping for the v1 API: HTTP status -> a stable machine-readable
// kind. Mirrors web/src/api/errors.ts.
//
// Server fact (crates/sandbox-api/src/lib.rs): error responses from
// handlers are PLAIN-TEXT bodies with an HTTP status — handlers return
// (StatusCode, String). The ErrorEnvelope JSON object only appears inside
// ExecutionResultV1.error, never as an HTTP error body. errorFromStatus()
// therefore treats the body as plain text, but still parses it as JSON
// when it happens to be an envelope (defensive, matching the web client).

import type { ErrorCode } from "./types.ts";

export type ApiErrorKind =
  | "invalid_request"
  | "unauthorized"
  | "forbidden"
  | "not_found"
  | "conflict"
  | "rate_limited"
  | "quota_exceeded"
  | "capacity"
  | "timed_out"
  | "isolation_unavailable"
  | "runtime_failure"
  | "server_error"
  | "network"
  | "unknown";

export class ApiError extends Error {
  readonly kind: ApiErrorKind;
  readonly status: number | null;
  readonly code: ErrorCode | null;
  readonly retryable: boolean;
  /** Raw server message, for a details view only. */
  readonly serverMessage: string | null;

  constructor(
    kind: ApiErrorKind,
    status: number | null,
    message: string,
    opts: {
      code?: ErrorCode | null;
      retryable?: boolean;
      serverMessage?: string | null;
    } = {},
  ) {
    super(message);
    this.name = "ApiError";
    this.kind = kind;
    this.status = status;
    this.code = opts.code ?? null;
    this.retryable = opts.retryable ?? false;
    this.serverMessage = opts.serverMessage ?? null;
  }
}

/** Map an HTTP status (and optional v1 error envelope) to an ApiError. */
export function errorFromStatus(status: number, bodyText: string): ApiError {
  let code: ErrorCode | null = null;
  let serverMessage: string | null = null;
  let retryable = false;
  try {
    const parsed: unknown = JSON.parse(bodyText);
    if (parsed && typeof parsed === "object") {
      const obj = parsed as Record<string, unknown>;
      // Error responses are either a bare string (the handlers' plain-text
      // bodies) or an ErrorEnvelope { code, message, retryable }.
      if (typeof obj.code === "string") code = obj.code as ErrorCode;
      if (typeof obj.message === "string") serverMessage = obj.message;
      if (typeof obj.retryable === "boolean") retryable = obj.retryable;
    }
  } catch {
    serverMessage = bodyText || null;
  }

  switch (status) {
    case 400:
      return new ApiError("invalid_request", status, serverMessage ?? "Invalid request.", {
        code,
        retryable,
        serverMessage,
      });
    case 401:
      return new ApiError("unauthorized", status, "Not signed in, or the credential was rejected.", {
        code,
        retryable: false,
        serverMessage,
      });
    case 403:
      return new ApiError("forbidden", status, "This account is not allowed to do that.", {
        code,
        retryable: false,
        serverMessage,
      });
    case 404:
      return new ApiError("not_found", status, "That job, file, or artifact was not found.", {
        code,
        retryable: false,
        serverMessage,
      });
    case 409:
      return new ApiError("conflict", status, "That request conflicts with something that already exists.", {
        code,
        retryable: false,
        serverMessage,
      });
    case 429:
      return new ApiError("rate_limited", status, "Too many requests. Please wait a moment and try again.", {
        code,
        retryable: true,
        serverMessage,
      });
    case 503: {
      const text = (serverMessage ?? "").toLowerCase();
      if (text.includes("queue")) {
        return new ApiError("capacity", status, "The job queue is full. Please try again shortly.", {
          code,
          retryable: true,
          serverMessage,
        });
      }
      return new ApiError("capacity", status, "The server has no free execution slot right now.", {
        code,
        retryable: true,
        serverMessage,
      });
    }
    default:
      if (status >= 500) {
        return new ApiError("server_error", status, "The server had a problem. Nothing was run.", {
          code,
          retryable: false,
          serverMessage,
        });
      }
      return new ApiError("unknown", status, `Unexpected response (${status}).`, {
        code,
        retryable,
        serverMessage,
      });
  }
}

/** Map a v1 error code (from an ExecutionResultV1.error envelope) to a kind. */
export function kindFromErrorCode(code: ErrorCode | null | undefined): ApiErrorKind {
  switch (code) {
    case "invalid_request":
      return "invalid_request";
    case "unauthorized":
      return "unauthorized";
    case "unsupported":
      return "invalid_request";
    case "resource_limit":
      return "quota_exceeded";
    case "timed_out":
      return "timed_out";
    case "isolation_unavailable":
      return "isolation_unavailable";
    case "runtime_failure":
      return "runtime_failure";
    case "not_found":
      return "not_found";
    case "internal":
      return "server_error";
    default:
      return "unknown";
  }
}

export function networkError(): ApiError {
  return new ApiError(
    "network",
    null,
    "Could not reach the CortexEnv server. Check that it is running and that the base URL is correct.",
    { retryable: true },
  );
}
