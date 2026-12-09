/**
 * Minimal CortexEnv v1 API client. Deliberately free of the `vscode`
 * module so it can be exercised in plain Node (see `test/smoke.mjs`).
 *
 * API contract (see `docs/openapi-v1.yaml` + `docs/agent-sessions.md`):
 * - POST /v1/execute            {language, code} -> ExecutionResult
 * - POST /v1/execute/async      {language, code} -> bare job UUID (202)
 * - GET  /v1/executions         -> {jobs: JobStatus[], next_cursor}
 * - GET  /v1/executions/{id}    -> JobStatus
 * - POST /v1/agent/sessions     {title?} -> AgentSession
 * - GET  /v1/agent/sessions     -> AgentSession[]
 * - GET  /v1/agent/sessions/{id} -> AgentSession
 * - DELETE /v1/agent/sessions/{id}
 * - POST /v1/agent/sessions/{id}/run {task} -> SessionRunResult
 *
 * Auth: `X-API-Key` header when an API key is configured.
 */

export interface ExecutionResult {
  id: string;
  exit_code: number;
  stdout: string;
  stderr: string;
  timed_out: boolean;
  duration_ms: number;
  completed_at: string;
}

export interface JobStatus {
  id: string;
  status: string;
  result?: ExecutionResult | null;
  error?: string | null;
}

export interface ChatMessage {
  role: string;
  content: string;
}

export interface AgentSession {
  id: string;
  title: string;
  status: string;
  owner?: string | null;
  messages: ChatMessage[];
  steps: unknown[];
  executions_total: number;
  model_calls_total: number;
  created_at: string;
  updated_at: string;
}

/** Result of POST /v1/agent/sessions/{id}/run. */
export interface SessionRunResult {
  session: AgentSession;
  answer: string;
  iterations: number;
  repairs: number;
  model_calls: number;
  tokens_estimated: number;
  partial: boolean;
  is_final: boolean;
}

export interface ExecutionList {
  jobs: JobStatus[];
  next_cursor?: string | null;
}

/** Minimal fetch surface the client needs (keeps the type usable without DOM lib). */
export interface FetchResponse {
  ok: boolean;
  status: number;
  text(): Promise<string>;
}

export type FetchFn = (
  input: string,
  init?: { method?: string; headers?: Record<string, string>; body?: string },
) => Promise<FetchResponse>;

export class CortexEnvError extends Error {
  constructor(
    message: string,
    public readonly status?: number,
  ) {
    super(message);
    this.name = 'CortexEnvError';
  }
}

export class CortexEnvClient {
  constructor(
    private readonly baseUrl: string,
    private readonly apiKey = '',
    private readonly fetchFn: FetchFn = (globalThis as unknown as { fetch: FetchFn }).fetch,
  ) {}

  private headers(): Record<string, string> {
    const headers: Record<string, string> = { 'Content-Type': 'application/json' };
    if (this.apiKey) {
      headers['X-API-Key'] = this.apiKey;
    }
    return headers;
  }

  private async request<T>(method: string, path: string, body?: unknown): Promise<T> {
    const url = `${this.baseUrl.replace(/\/+$/, '')}${path}`;
    let response: FetchResponse;
    try {
      response = await this.fetchFn(url, {
        method,
        headers: this.headers(),
        body: body === undefined ? undefined : JSON.stringify(body),
      });
    } catch (error) {
      throw new CortexEnvError(
        `Cannot reach CortexEnv at ${this.baseUrl}: ${error instanceof Error ? error.message : String(error)}`,
      );
    }
    const text = await response.text();
    if (!response.ok) {
      throw new CortexEnvError(
        `CortexEnv ${method} ${path} failed (${response.status}): ${text.slice(0, 300)}`,
        response.status,
      );
    }
    return text ? (JSON.parse(text) as T) : (undefined as T);
  }

  /** Run code synchronously; returns the bare ExecutionResult. */
  execute(language: string, code: string): Promise<ExecutionResult> {
    return this.request<ExecutionResult>('POST', '/v1/execute', { language, code });
  }

  /** Queue an execution; returns the bare job UUID. */
  async executeAsync(language: string, code: string): Promise<string> {
    return this.request<string>('POST', '/v1/execute/async', { language, code });
  }

  listExecutions(limit = 20): Promise<ExecutionList> {
    return this.request<ExecutionList>('GET', `/v1/executions?limit=${limit}`);
  }

  getExecution(id: string): Promise<JobStatus> {
    return this.request<JobStatus>('GET', `/v1/executions/${encodeURIComponent(id)}`);
  }

  createSession(title?: string): Promise<AgentSession> {
    return this.request<AgentSession>(
      'POST',
      '/v1/agent/sessions',
      title === undefined ? {} : { title },
    );
  }

  listSessions(): Promise<AgentSession[]> {
    return this.request<AgentSession[]>('GET', '/v1/agent/sessions');
  }

  getSession(id: string): Promise<AgentSession> {
    return this.request<AgentSession>('GET', `/v1/agent/sessions/${encodeURIComponent(id)}`);
  }

  deleteSession(id: string): Promise<void> {
    return this.request<void>('DELETE', `/v1/agent/sessions/${encodeURIComponent(id)}`);
  }

  /**
   * Run the agent loop for a session with a task.
   * POST /v1/agent/sessions/{id}/run {"task": "..."}.
   * Errors: 404 unknown/other-owner session, 503 agent LLM not
   * configured, 422 run failed — all surface as CortexEnvError.
   */
  runSession(sessionId: string, task: string): Promise<SessionRunResult> {
    return this.request<SessionRunResult>(
      'POST',
      `/v1/agent/sessions/${encodeURIComponent(sessionId)}/run`,
      { task },
    );
  }
}
