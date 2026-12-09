import { afterEach, describe, expect, it, vi } from "vitest";
import { CortexEnvClient } from "../src/api/client";

describe("CortexEnvClient approvals", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  function mockFetch(body: unknown, status = 200) {
    const text = typeof body === "string" ? body : JSON.stringify(body);
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({
        ok: status >= 200 && status < 300,
        status,
        text: async () => text,
        json: async () => JSON.parse(text),
        headers: new Headers({ "Content-Type": "application/json" }),
        blob: async () => new Blob([text]),
      })),
    );
  }

  function lastCall(): [string, RequestInit] {
    const fetchMock = fetch as unknown as ReturnType<typeof vi.fn>;
    return fetchMock.mock.calls.at(-1) as [string, RequestInit];
  }

  const record = {
    id: "11111111-2222-3333-4444-555555555555",
    action: "finalize_result",
    job_id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
    target: "job aaaaaaaa",
    requested_by: "alice",
    reason: "numbers verified",
    status: "pending",
    created_at: "2026-12-09T00:00:00Z",
    expires_at: "2026-12-09T00:15:00Z",
    decided_by: null,
    decided_at: null,
    consumed: false,
  };

  it("creates a finalize_result approval with the right body", async () => {
    mockFetch(record, 201);
    const client = new CortexEnvClient("", { kind: "api-key", credential: "k" });
    const created = await client.createApproval({
      action: "finalize_result",
      jobId: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
      target: "job aaaaaaaa",
      reason: "numbers verified",
    });
    expect(created.id).toBe(record.id);
    expect(created.status).toBe("pending");
    const [url, init] = lastCall();
    expect(url).toBe("/v1/approvals");
    expect(init.method).toBe("POST");
    const body = JSON.parse(init.body as string);
    expect(body.action).toBe("finalize_result");
    expect(body.job_id).toBe("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
    expect(body.target).toBe("job aaaaaaaa");
  });

  it("lists approvals", async () => {
    mockFetch({ approvals: [record] });
    const client = new CortexEnvClient("", { kind: "api-key", credential: "k" });
    const res = await client.listApprovals();
    expect(res.approvals).toHaveLength(1);
    expect(res.approvals.at(0)?.action).toBe("finalize_result");
    const [url, init] = lastCall();
    expect(url).toBe("/v1/approvals");
    expect(init.method).toBe("GET");
  });

  it("approves and denies by id", async () => {
    mockFetch({ ...record, status: "approved" });
    const client = new CortexEnvClient("", { kind: "api-key", credential: "k" });
    const approved = await client.approveApproval(record.id);
    expect(approved.status).toBe("approved");
    expect(lastCall()[0]).toBe(`/v1/approvals/${record.id}/approve`);

    mockFetch({ ...record, status: "denied" });
    const denied = await client.denyApproval(record.id);
    expect(denied.status).toBe("denied");
    expect(lastCall()[0]).toBe(`/v1/approvals/${record.id}/deny`);
  });
});
