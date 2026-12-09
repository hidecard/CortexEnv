/**
 * Smoke test for the compiled client (out/client.js) against a stub
 * CortexEnv v1 API. Run with `npm test` (compiles first) or directly:
 * `node test/smoke.mjs`. No VS Code needed — client.ts is vscode-free.
 */
import assert from 'node:assert/strict';
import http from 'node:http';
import { CortexEnvClient } from '../out/client.js';

const JOB_ID = '4a453510-8749-408a-86d3-16a424a76cc4';
const SESSION_ID = '940e2748-bff5-4d4f-a065-fcac73bd5a51';

function readBody(req) {
  return new Promise((resolve) => {
    let data = '';
    req.on('data', (chunk) => (data += chunk));
    req.on('end', () => resolve(data ? JSON.parse(data) : {}));
  });
}

function json(res, status, value) {
  res.writeHead(status, { 'Content-Type': 'application/json' });
  res.end(JSON.stringify(value));
}

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://127.0.0.1');
  const body = req.method === 'GET' || req.method === 'DELETE' ? {} : await readBody(req);
  if (req.method === 'POST' && url.pathname === '/v1/execute') {
    assert.equal(body.language, 'python');
    return json(res, 200, {
      id: JOB_ID,
      exit_code: 0,
      stdout: 'smoke-ok\n',
      stderr: '',
      timed_out: false,
      duration_ms: 19,
      completed_at: '2026-12-09T12:00:00Z',
    });
  }
  if (req.method === 'POST' && url.pathname === '/v1/execute/async') {
    return json(res, 202, JOB_ID);
  }
  if (req.method === 'GET' && url.pathname === '/v1/executions') {
    return json(res, 200, {
      jobs: [{ id: JOB_ID, status: 'completed', result: { id: JOB_ID, exit_code: 0, stdout: 'smoke-ok\n', stderr: '', timed_out: false, duration_ms: 19, completed_at: '2026-12-09T12:00:00Z' } }],
      next_cursor: null,
    });
  }
  if (req.method === 'GET' && url.pathname === `/v1/executions/${JOB_ID}`) {
    return json(res, 200, { id: JOB_ID, status: 'completed', result: null });
  }
  if (req.method === 'POST' && url.pathname === '/v1/agent/sessions') {
    return json(res, 200, {
      id: SESSION_ID,
      title: body.title ?? 'Untitled session',
      status: 'active',
      owner: null,
      messages: [],
      steps: [],
      executions_total: 0,
      model_calls_total: 0,
      created_at: '2026-12-09T12:00:00Z',
      updated_at: '2026-12-09T12:00:00Z',
    });
  }
  if (req.method === 'GET' && url.pathname === '/v1/agent/sessions') {
    return json(res, 200, [{ id: SESSION_ID, title: 'Smoke session', status: 'active', owner: null, messages: [], steps: [], executions_total: 0, model_calls_total: 0, created_at: '2026-12-09T12:00:00Z', updated_at: '2026-12-09T12:00:00Z' }]);
  }
  if (req.method === 'GET' && url.pathname === `/v1/agent/sessions/${SESSION_ID}`) {
    return json(res, 200, { id: SESSION_ID, title: 'Smoke session', status: 'active', owner: null, messages: [{ role: 'user', content: 'hi' }], steps: [], executions_total: 1, model_calls_total: 1, created_at: '2026-12-09T12:00:00Z', updated_at: '2026-12-09T12:00:00Z' });
  }
  if (req.method === 'DELETE' && url.pathname === `/v1/agent/sessions/${SESSION_ID}`) {
    res.writeHead(204);
    return res.end();
  }
  if (req.method === 'POST' && url.pathname === `/v1/agent/sessions/${SESSION_ID}/run`) {
    assert.equal(body.task, 'add 2 and 2');
    return json(res, 200, {
      session: { id: SESSION_ID, title: 'Smoke session', status: 'active', owner: null, messages: [], steps: [], executions_total: 1, model_calls_total: 1, created_at: '2026-12-09T12:00:00Z', updated_at: '2026-12-09T12:00:00Z' },
      answer: '4',
      iterations: 2,
      repairs: 0,
      model_calls: 1,
      tokens_estimated: 42,
      partial: false,
      is_final: true,
    });
  }
  if (req.method === 'POST' && url.pathname === '/v1/agent/sessions/missing/run') {
    return json(res, 404, { error: 'unknown session' });
  }
  if (req.method === 'POST' && url.pathname === '/v1/agent/sessions/unconfigured/run') {
    return json(res, 503, { error: 'agent LLM not configured' });
  }
  if (req.method === 'GET' && url.pathname === '/v1/agent/sessions/missing') {
    return json(res, 404, { error: 'not found' });
  }
  return json(res, 404, { error: 'unknown route in stub' });
});

await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
const baseUrl = `http://127.0.0.1:${server.address().port}`;
const client = new CortexEnvClient(baseUrl, 'test-key');

try {
  const result = await client.execute('python', "print('smoke-ok')");
  assert.equal(result.stdout, 'smoke-ok\n');
  assert.equal(result.exit_code, 0);
  console.log('PASS execute');

  const jobId = await client.executeAsync('python', "print('x')");
  assert.equal(jobId, JOB_ID);
  console.log('PASS executeAsync');

  const list = await client.listExecutions();
  assert.equal(list.jobs.length, 1);
  assert.equal(list.jobs[0].status, 'completed');
  console.log('PASS listExecutions');

  const job = await client.getExecution(JOB_ID);
  assert.equal(job.status, 'completed');
  console.log('PASS getExecution');

  const created = await client.createSession('Smoke session');
  assert.equal(created.id, SESSION_ID);
  assert.equal(created.title, 'Smoke session');
  console.log('PASS createSession');

  const sessions = await client.listSessions();
  assert.equal(sessions.length, 1);
  console.log('PASS listSessions');

  const shown = await client.getSession(SESSION_ID);
  assert.equal(shown.messages.length, 1);
  assert.equal(shown.messages[0].role, 'user');
  console.log('PASS getSession');

  await client.deleteSession(SESSION_ID);
  console.log('PASS deleteSession');

  const run = await client.runSession(SESSION_ID, 'add 2 and 2');
  assert.equal(run.answer, '4');
  assert.equal(run.iterations, 2);
  assert.equal(run.model_calls, 1);
  assert.equal(run.is_final, true);
  console.log('PASS runSession');

  await assert.rejects(() => client.runSession('missing', 'x'), /404/);
  console.log('PASS runSession 404 surfaces as error');

  await assert.rejects(() => client.runSession('unconfigured', 'x'), /503|not configured/);
  console.log('PASS runSession 503 surfaces as error');

  await assert.rejects(() => client.getSession('missing'), /404/);
  console.log('PASS 404 surfaces as error');

  const unreachable = new CortexEnvClient('http://127.0.0.1:1');
  await assert.rejects(() => unreachable.execute('python', 'x'), /Cannot reach CortexEnv/);
  console.log('PASS unreachable server surfaces as error');

  console.log('SMOKE OK — 13 checks passed');
} finally {
  server.close();
}
