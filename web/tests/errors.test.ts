import { describe, expect, it } from "vitest";
import { errorFromStatus, kindFromErrorCode, networkError } from "../src/api/errors";

describe("errorFromStatus", () => {
  it("maps 400 to invalid_request", () => {
    const e = errorFromStatus(400, "invalid request: bad timeout");
    expect(e.kind).toBe("invalid_request");
    expect(e.status).toBe(400);
    expect(e.retryable).toBe(false);
  });

  it("maps 401 to unauthorized", () => {
    const e = errorFromStatus(401, "unauthorized");
    expect(e.kind).toBe("unauthorized");
    expect(e.retryable).toBe(false);
  });

  it("maps 403 to forbidden", () => {
    expect(errorFromStatus(403, "forbidden").kind).toBe("forbidden");
  });

  it("maps 404 to not_found", () => {
    expect(errorFromStatus(404, "execution not found").kind).toBe("not_found");
  });

  it("maps 409 to conflict", () => {
    expect(errorFromStatus(409, "execution ID already exists").kind).toBe("conflict");
  });

  it("maps 429 to rate_limited and retryable", () => {
    const e = errorFromStatus(429, "too many requests");
    expect(e.kind).toBe("rate_limited");
    expect(e.retryable).toBe(true);
  });

  it("maps 503 with a queue message to capacity", () => {
    const e = errorFromStatus(503, "job queue is full");
    expect(e.kind).toBe("capacity");
    expect(e.retryable).toBe(true);
  });

  it("maps other 503 to capacity", () => {
    expect(errorFromStatus(503, "no slot").kind).toBe("capacity");
  });

  it("maps 500 to server_error", () => {
    expect(errorFromStatus(500, "boom").kind).toBe("server_error");
  });

  it("parses an ErrorEnvelope body when present", () => {
    const e = errorFromStatus(
      400,
      JSON.stringify({ code: "invalid_request", message: "bad code", retryable: false }),
    );
    expect(e.code).toBe("invalid_request");
    expect(e.serverMessage).toBe("bad code");
  });
});

describe("kindFromErrorCode", () => {
  it("maps timed_out, isolation_unavailable, resource_limit", () => {
    expect(kindFromErrorCode("timed_out")).toBe("timed_out");
    expect(kindFromErrorCode("isolation_unavailable")).toBe("isolation_unavailable");
    expect(kindFromErrorCode("resource_limit")).toBe("quota_exceeded");
    expect(kindFromErrorCode("runtime_failure")).toBe("runtime_failure");
    expect(kindFromErrorCode("internal")).toBe("server_error");
    expect(kindFromErrorCode(null)).toBe("unknown");
  });
});

describe("networkError", () => {
  it("is retryable with no status", () => {
    const e = networkError();
    expect(e.kind).toBe("network");
    expect(e.status).toBeNull();
    expect(e.retryable).toBe(true);
  });
});
