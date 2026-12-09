/**
 * Glue tests for the compiled extension (out/extension.js).
 *
 * The `vscode` module does not exist outside VS Code, so this harness
 * patches `Module._load` to return a stub vscode API, loads the real
 * compiled extension, calls `activate()` with a stub context, and
 * drives the registered commands against a stub CortexEnv v1 API
 * (same contract as test/smoke.mjs, plus /run routes and error paths).
 *
 * Run with `npm test` (compiles first) or directly:
 * `node test/glue.mjs`. No VS Code needed.
 */
import assert from 'node:assert/strict';
import http from 'node:http';
import Module from 'node:module';
import { createRequire } from 'node:module';

const JOB_ID = '4a453510-8749-408a-86d3-16a424a76cc4';
const SESSION_ID = '940e2748-bff5-4d4f-a065-fcac73bd5a51';

/* ------------------------------------------------------------------ */
/* Stub `vscode` API                                                   */
/* ------------------------------------------------------------------ */

function makeChannel(name) {
  return {
    name,
    text: '',
    shown: false,
    append(value) {
      this.text += value;
    },
    appendLine(value) {
      this.text += `${value}\n`;
    },
    show() {
      this.shown = true;
    },
    dispose() {},
  };
}

function makeStatusBarItem() {
  return {
    text: '',
    tooltip: '',
    command: '',
    visible: false,
    show() {
      this.visible = true;
    },
    hide() {
      this.visible = false;
    },
    dispose() {},
  };
}

function makeEditor({ fileName, languageId, text, selectedText }) {
  const selection = { isEmpty: selectedText === undefined, _selectedText: selectedText };
  return {
    document: {
      fileName,
      languageId,
      getText(range) {
        if (range && range._selectedText !== undefined) {
          return range._selectedText;
        }
        return text;
      },
    },
    selection,
  };
}

function createVscodeStub() {
  const stub = {
    // Mutable test controls.
    config: { baseUrl: '', apiKey: '', defaultLanguage: 'python' },
    activeTextEditor: undefined,
    // showQuickPick picks the first item unless overridden.
    pick: (items) => items[0],
    // showInputBox returns this value unless overridden.
    inputValue: undefined,
    input: async () => stub.inputValue,
    // Recorded calls.
    commands: new Map(),
    channels: [],
    statusBars: [],
    warnings: [],
    errors: [],
    infos: [],
  };

  stub.vscode = {
    StatusBarAlignment: { Left: 1, Right: 2 },
    commands: {
      registerCommand(id, handler) {
        stub.commands.set(id, handler);
        return { dispose() {} };
      },
    },
    window: {
      get activeTextEditor() {
        return stub.activeTextEditor;
      },
      createOutputChannel(name) {
        const channel = makeChannel(name);
        stub.channels.push(channel);
        return channel;
      },
      createStatusBarItem() {
        const item = makeStatusBarItem();
        stub.statusBars.push(item);
        return item;
      },
      async showWarningMessage(message) {
        stub.warnings.push(message);
        return undefined;
      },
      async showErrorMessage(message) {
        stub.errors.push(message);
        return undefined;
      },
      async showInformationMessage(message) {
        stub.infos.push(message);
        return undefined;
      },
      async showQuickPick(items, _options) {
        return stub.pick(items);
      },
      async showInputBox(options) {
        return stub.input(options);
      },
    },
    workspace: {
      getConfiguration(_section) {
        return {
          get(key) {
            return stub.config[key];
          },
        };
      },
    },
  };
  return stub;
}

function createContextStub() {
  const state = new Map();
  return {
    subscriptions: [],
    workspaceState: {
      get(key) {
        return state.get(key);
      },
      async update(key, value) {
        if (value === undefined) {
          state.delete(key);
        } else {
          state.set(key, value);
        }
      },
    },
    _state: state,
  };
}

/* ------------------------------------------------------------------ */
/* Stub CortexEnv v1 API                                               */
/* ------------------------------------------------------------------ */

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

function sessionPayload(id, title, messages = []) {
  return {
    id,
    title,
    status: 'active',
    owner: null,
    messages,
    steps: [],
    executions_total: messages.length,
    model_calls_total: messages.length,
    created_at: '2026-12-09T12:00:00Z',
    updated_at: '2026-12-09T12:00:00Z',
  };
}

const requests = [];
let jobPolls = 0;

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://127.0.0.1');
  const body = req.method === 'GET' || req.method === 'DELETE' ? {} : await readBody(req);
  requests.push({ method: req.method, path: url.pathname, body });
  if (req.method === 'POST' && url.pathname === '/v1/execute') {
    return json(res, 200, {
      id: JOB_ID,
      exit_code: 0,
      stdout: 'glue-ok\n',
      stderr: '',
      timed_out: false,
      duration_ms: 11,
      completed_at: '2026-12-09T12:00:00Z',
    });
  }
  if (req.method === 'POST' && url.pathname === '/v1/execute/async') {
    jobPolls = 0;
    return json(res, 202, JOB_ID);
  }
  if (req.method === 'GET' && url.pathname === `/v1/executions/${JOB_ID}`) {
    jobPolls += 1;
    if (jobPolls < 2) {
      return json(res, 200, { id: JOB_ID, status: 'running', result: null });
    }
    return json(res, 200, {
      id: JOB_ID,
      status: 'completed',
      result: {
        id: JOB_ID,
        exit_code: 0,
        stdout: 'async-ok\n',
        stderr: '',
        timed_out: false,
        duration_ms: 11,
        completed_at: '2026-12-09T12:00:00Z',
      },
    });
  }
  if (req.method === 'GET' && url.pathname === '/v1/executions') {
    return json(res, 200, { jobs: [{ id: JOB_ID, status: 'completed', result: null }], next_cursor: null });
  }
  if (req.method === 'POST' && url.pathname === '/v1/agent/sessions') {
    return json(res, 200, sessionPayload(SESSION_ID, body.title ?? 'Untitled session'));
  }
  if (req.method === 'GET' && url.pathname === '/v1/agent/sessions') {
    return json(res, 200, [sessionPayload(SESSION_ID, 'Glue session')]);
  }
  if (req.method === 'GET' && url.pathname === `/v1/agent/sessions/${SESSION_ID}`) {
    return json(res, 200, sessionPayload(SESSION_ID, 'Glue session', [{ role: 'user', content: 'hi' }]));
  }
  if (req.method === 'GET' && url.pathname === '/v1/agent/sessions/missing') {
    return json(res, 404, { error: 'not found' });
  }
  if (req.method === 'POST' && url.pathname === `/v1/agent/sessions/${SESSION_ID}/run`) {
    return json(res, 200, {
      session: sessionPayload(SESSION_ID, 'Glue session'),
      answer: 'The answer is 4.\n',
      iterations: 2,
      repairs: 1,
      model_calls: 2,
      tokens_estimated: 128,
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
  return json(res, 404, { error: 'unknown route in stub' });
});

/* ------------------------------------------------------------------ */
/* Test run                                                            */
/* ------------------------------------------------------------------ */

await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
const baseUrl = `http://127.0.0.1:${server.address().port}`;

const stub = createVscodeStub();
stub.config.baseUrl = baseUrl;
const context = createContextStub();

// Patch Module._load so `require('vscode')` inside the compiled
// extension returns the stub, then load the real extension.
const originalLoad = Module._load;
Module._load = function (request, ...rest) {
  if (request === 'vscode') {
    return stub.vscode;
  }
  return originalLoad.call(this, request, ...rest);
};
const require = createRequire(import.meta.url);
const extension = require('../out/extension.js');
Module._load = originalLoad;

extension.activate(context);
const channel = stub.channels[0];
const statusBar = stub.statusBars[0];

function reset() {
  requests.length = 0;
  stub.warnings.length = 0;
  stub.errors.length = 0;
  stub.infos.length = 0;
  channel.text = '';
  channel.shown = false;
  stub.config.baseUrl = baseUrl;
}

async function runCommand(id) {
  const handler = stub.commands.get(id);
  assert.ok(handler, `command ${id} is registered`);
  await handler();
}

let passed = 0;
function pass(name) {
  passed += 1;
  console.log(`PASS ${name}`);
}

try {
  // 1. Commands registered.
  for (const id of [
    'cortexenv.runFile',
    'cortexenv.runFileAsync',
    'cortexenv.runSelection',
    'cortexenv.showExecutions',
    'cortexenv.createSession',
    'cortexenv.listSessions',
    'cortexenv.showSession',
    'cortexenv.clearSession',
    'cortexenv.runSession',
  ]) {
    assert.ok(stub.commands.has(id), `command ${id} registered`);
  }
  pass('commands registered (9, incl. runSession)');

  // 2. runFile (sync): python mapping + result in output channel.
  reset();
  stub.activeTextEditor = makeEditor({
    fileName: '/tmp/test.py',
    languageId: 'python',
    text: "print('hi')",
  });
  await runCommand('cortexenv.runFile');
  assert.equal(requests.length, 1);
  assert.equal(requests[0].path, '/v1/execute');
  assert.equal(requests[0].body.language, 'python');
  assert.equal(requests[0].body.code, "print('hi')");
  assert.match(channel.text, /glue-ok/);
  assert.match(channel.text, /exit 0/);
  pass('runFile sync (python mapping, output shown)');

  // 3. runFile: .js file maps to javascript.
  reset();
  stub.activeTextEditor = makeEditor({
    fileName: '/tmp/test.js',
    languageId: 'javascript',
    text: 'console.log(1)',
  });
  await runCommand('cortexenv.runFile');
  assert.equal(requests[0].body.language, 'javascript');
  pass('runFile language mapping (.js -> javascript)');

  // 4. runSelection runs only the selected text.
  reset();
  stub.activeTextEditor = makeEditor({
    fileName: '/tmp/test.py',
    languageId: 'python',
    text: "x = 1\nprint(x)",
    selectedText: 'print(x)',
  });
  await runCommand('cortexenv.runSelection');
  assert.equal(requests[0].path, '/v1/execute');
  assert.equal(requests[0].body.code, 'print(x)');
  pass('runSelection runs selected text only');

  // 5. runFileAsync polls until the job completes.
  reset();
  stub.activeTextEditor = makeEditor({
    fileName: '/tmp/test.py',
    languageId: 'python',
    text: "print('slow')",
  });
  await runCommand('cortexenv.runFileAsync');
  assert.equal(requests[0].path, '/v1/execute/async');
  const polls = requests.filter((r) => r.path === `/v1/executions/${JOB_ID}`);
  assert.ok(polls.length >= 2, `polled ${polls.length} times (running, then completed)`);
  assert.match(channel.text, /async-ok/);
  pass('runFileAsync polls until done');

  // 6. createSession: title prompt, active session, status bar.
  reset();
  stub.inputValue = 'Glue session';
  await runCommand('cortexenv.createSession');
  assert.equal(requests[0].path, '/v1/agent/sessions');
  assert.equal(requests[0].body.title, 'Glue session');
  assert.equal(context._state.get('cortexenv.activeSessionId'), SESSION_ID);
  assert.equal(statusBar.visible, true);
  assert.match(statusBar.text, /CortexEnv session/);
  pass('createSession sets active session + status bar');

  // 7. listSessions: picking one makes it active and shows history.
  reset();
  await context.workspaceState.update('cortexenv.activeSessionId', undefined);
  await runCommand('cortexenv.listSessions');
  assert.equal(requests[0].path, '/v1/agent/sessions');
  assert.equal(context._state.get('cortexenv.activeSessionId'), SESSION_ID);
  pass('listSessions activates picked session');

  // 8. showSession displays the session's messages.
  reset();
  await runCommand('cortexenv.showSession');
  assert.equal(requests[0].path, `/v1/agent/sessions/${SESSION_ID}`);
  assert.match(channel.text, /\[user\] hi/);
  pass('showSession shows session messages');

  // 9. runSession posts the task and shows the answer.
  reset();
  stub.inputValue = 'add 2 and 2';
  await runCommand('cortexenv.runSession');
  assert.equal(requests[0].path, `/v1/agent/sessions/${SESSION_ID}/run`);
  assert.equal(requests[0].body.task, 'add 2 and 2');
  assert.match(channel.text, /The answer is 4/);
  assert.match(channel.text, /2 iterations · 1 repairs · 2 model calls/);
  pass('runSession posts task, shows answer + stats');

  // 10. runSession without an active session warns, calls nothing.
  reset();
  await context.workspaceState.update('cortexenv.activeSessionId', undefined);
  await runCommand('cortexenv.runSession');
  assert.equal(requests.length, 0);
  assert.equal(stub.warnings.length, 1);
  assert.match(stub.warnings[0], /No active CortexEnv session/);
  pass('runSession without active session warns');

  // 11. runFile with no editor warns, calls nothing.
  reset();
  stub.activeTextEditor = undefined;
  await runCommand('cortexenv.runFile');
  assert.equal(requests.length, 0);
  assert.equal(stub.warnings.length, 1);
  assert.match(stub.warnings[0], /No file open/);
  pass('runFile with no editor warns');

  // 12. Unreachable server: readable error, no crash.
  reset();
  stub.config.baseUrl = 'http://127.0.0.1:1';
  stub.activeTextEditor = makeEditor({
    fileName: '/tmp/test.py',
    languageId: 'python',
    text: 'x = 1',
  });
  await runCommand('cortexenv.runFile');
  assert.equal(stub.errors.length, 1);
  assert.match(stub.errors[0], /Cannot reach CortexEnv/);
  assert.match(channel.text, /error: Cannot reach CortexEnv/);
  pass('unreachable server surfaces readable error');

  // 13. showSession 404: readable error, no crash.
  reset();
  await context.workspaceState.update('cortexenv.activeSessionId', 'missing');
  await runCommand('cortexenv.showSession');
  assert.equal(stub.errors.length, 1);
  assert.match(stub.errors[0], /404/);
  pass('showSession 404 surfaces readable error');

  // 14. runSession 503 (LLM not configured): readable error, no crash.
  reset();
  await context.workspaceState.update('cortexenv.activeSessionId', 'unconfigured');
  stub.inputValue = 'do a thing';
  await runCommand('cortexenv.runSession');
  assert.equal(stub.errors.length, 1);
  assert.match(stub.errors[0], /503|not configured/);
  pass('runSession 503 surfaces readable error');

  // 15. runSession 404 (unknown session): readable error, no crash.
  reset();
  await context.workspaceState.update('cortexenv.activeSessionId', 'missing');
  stub.inputValue = 'do a thing';
  await runCommand('cortexenv.runSession');
  assert.equal(stub.errors.length, 1);
  assert.match(stub.errors[0], /404/);
  pass('runSession 404 surfaces readable error');

  console.log(`GLUE OK — ${passed} checks passed`);
} finally {
  server.close();
}
