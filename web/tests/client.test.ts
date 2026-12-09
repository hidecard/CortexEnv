import { afterEach, describe, expect, it, vi } from "vitest";
import { buildExecutionRequest, CortexEnvClient, newExecutionId } from "../src/api/client";

describe("newExecutionId", () => {
  it("returns a UUID", () => {
    expect(newExecutionId()).toMatch(
      /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/,
    );
  });
});

describe("buildExecutionRequest", () => {
  it("builds a valid v1 request with safe defaults", () => {
    const req = buildExecutionRequest({ code: "print(1)" });
    expect(req.schema_version).toBe("v1");
    expect(req.runtime).toBe("python");
    expect(req.mode).toBe("analyze");
    expect(req.network).toBe("deny");
    expect(req.target).toBe("local");
    expect(req.runtime_version).toBeNull();
    expect(req.entrypoint).toBeNull();
    expect(req.workspace).toBeNull();
    expect(req.resources.timeout_ms).toBe(60_000);
    expect(req.resources.cpu_quota_millis).toBe(1000);
  });

  it("applies limit overrides", () => {
    const req = buildExecutionRequest({ code: "print(1)", limits: { timeout_ms: 5000 } });
    expect(req.resources.timeout_ms).toBe(5000);
    expect(req.resources.memory_bytes).toBe(256 * 1024 * 1024);
  });
});

describe("CortexEnvClient", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  function mockFetch(body: unknown, status = 200, contentType = "application/json") {
    const text = typeof body === "string" ? body : JSON.stringify(body);
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({
        ok: status >= 200 && status < 300,
        status,
        text: async () => text,
        json: async () => JSON.parse(text),
        headers: new Headers({ "Content-Type": contentType }),
        blob: async () => new Blob([text]),
      })),
    );
  }

  it("sends the API key header and relative URL by default", async () => {
    mockFetch({ jobs: [], next_cursor: null });
    const client = new CortexEnvClient("", { kind: "api-key", credential: "k" });
    await client.listExecutions(5);
    const fetchMock = fetch as unknown as ReturnType<typeof vi.fn>;
    expect(fetchMock).toHaveBeenCalledOnce();
    const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(url).toBe("/v1/executions?limit=5");
    expect((init.headers as Record<string, string>)["X-Api-Key"]).toBe("k");
  });

  it("sends a Bearer header for JWT auth", async () => {
    mockFetch({ jobs: [], next_cursor: null });
    const client = new CortexEnvClient("http://127.0.0.1:8080/", {
      kind: "jwt",
      credential: "tok",
    });
    await client.listExecutions(1);
    const fetchMock = fetch as unknown as ReturnType<typeof vi.fn>;
    const [, init] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect((init.headers as Record<string, string>)["Authorization"]).toBe("Bearer tok");
  });

  it("maps a 401 response to an unauthorized ApiError", async () => {
    mockFetch("unauthorized", 401, "text/plain");
    const client = new CortexEnvClient("", { kind: "api-key", credential: "bad" });
    await expect(client.listExecutions(1)).rejects.toMatchObject({ kind: "unauthorized" });
  });

  it("maps a 409 on async submit to conflict", async () => {
    mockFetch("execution ID already exists", 409, "text/plain");
    const client = new CortexEnvClient("", { kind: "api-key", credential: "k" });
    await expect(client.executeAsync({ code: "print(1)" })).rejects.toMatchObject({
      kind: "conflict",
    });
  });

  it("health() returns true for 'ok' and false otherwise", async () => {
    mockFetch("ok", 200, "text/plain");
    const client = new CortexEnvClient("", null);
    expect(await client.health()).toBe(true);
    mockFetch("nope", 200, "text/plain");
    expect(await client.health()).toBe(false);
  });

  it("builds a ws stream URL from the base URL", () => {
    const client = new CortexEnvClient("http://127.0.0.1:8080", null);
    const url = client.streamUrl("11111111-1111-1111-1111-111111111111");
    expect(url).toBe("ws://127.0.0.1:8080/v1/stream?id=11111111-1111-1111-1111-111111111111");
  });

  it("appends the credential as ?token= on the stream URL when authed", () => {
    const client = new CortexEnvClient("http://127.0.0.1:8080", {
      kind: "api-key",
      credential: "k-secret",
    });
    const url = client.streamUrl("11111111-1111-1111-1111-111111111111");
    expect(url).toBe(
      "ws://127.0.0.1:8080/v1/stream?id=11111111-1111-1111-1111-111111111111&token=k-secret",
    );
    // No credential, no token parameter (open server).
    const open = new CortexEnvClient("http://127.0.0.1:8080", null);
    expect(open.streamUrl("11111111-1111-1111-1111-111111111111")).not.toContain("token=");
  });
});
