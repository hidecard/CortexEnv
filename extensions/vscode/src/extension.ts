/**
 * CortexEnv VS Code extension — Phase 14 skeleton.
 *
 * Commands:
 * - Run current file / selection in the CortexEnv sandbox (sync or async).
 * - Show recent executions and re-display a result.
 * - Create / list / show agent sessions (HTTP session CRUD); the active
 *   session is shown in the status bar.
 * - Run a task in the active agent session (POST
 *   /v1/agent/sessions/{id}/run); the answer lands in the output channel.
 *
 * Honest limits (see README.md): code runs are stateless executions
 * through /v1/execute — they do not append to an agent session. Agent
 * runs go through the new /run endpoint; when the server has no LLM
 * configured it answers 503, surfaced here as a readable error.
 */

import * as vscode from 'vscode';
import {
  AgentSession,
  CortexEnvClient,
  CortexEnvError,
  ExecutionResult,
  JobStatus,
} from './client';

const ACTIVE_SESSION_KEY = 'cortexenv.activeSessionId';

/** File extension -> sandbox runtime. Only runtimes the API accepts. */
const EXTENSION_LANGUAGES: Record<string, string> = {
  '.py': 'python',
  '.js': 'javascript',
  '.mjs': 'javascript',
  '.cjs': 'javascript',
};

/** Editor languageId -> sandbox runtime. */
const LANGUAGE_ID_LANGUAGES: Record<string, string> = {
  python: 'python',
  javascript: 'javascript',
  javascriptreact: 'javascript',
};

function config(): vscode.WorkspaceConfiguration {
  return vscode.workspace.getConfiguration('cortexenv');
}

function makeClient(): CortexEnvClient {
  const cfg = config();
  return new CortexEnvClient(
    (cfg.get<string>('baseUrl') ?? 'http://127.0.0.1:8080').trim(),
    cfg.get<string>('apiKey') ?? '',
  );
}

function showResult(channel: vscode.OutputChannel, label: string, result: ExecutionResult): void {
  channel.appendLine(`── ${label} ──`);
  if (result.stdout) {
    channel.append(result.stdout.endsWith('\n') ? result.stdout : `${result.stdout}\n`);
  }
  if (result.stderr) {
    channel.appendLine('── stderr ──');
    channel.append(result.stderr.endsWith('\n') ? result.stderr : `${result.stderr}\n`);
  }
  channel.appendLine(
    `exit ${result.exit_code}${result.timed_out ? ' (timed out)' : ''} · ${result.duration_ms} ms · id ${result.id}`,
  );
  channel.show(true);
}

async function pickLanguage(
  editor: vscode.TextEditor,
): Promise<string | undefined> {
  const fromExt = EXTENSION_LANGUAGES[editor.document.fileName.slice(editor.document.fileName.lastIndexOf('.'))];
  if (fromExt) {
    return fromExt;
  }
  const fromId = LANGUAGE_ID_LANGUAGES[editor.document.languageId];
  if (fromId) {
    return fromId;
  }
  const fallback = config().get<string>('defaultLanguage') ?? 'python';
  const picked = await vscode.window.showQuickPick(['python', 'javascript'], {
    placeHolder: `No sandbox runtime mapped for this file type — pick one (default: ${fallback})`,
  });
  return picked ?? fallback;
}

function isTerminal(status: string): boolean {
  return ['completed', 'failed', 'cancelled', 'timeout'].includes(status.toLowerCase());
}

async function pollExecution(
  client: CortexEnvClient,
  jobId: string,
  channel: vscode.OutputChannel,
): Promise<JobStatus | undefined> {
  const deadline = Date.now() + 5 * 60_000;
  while (Date.now() < deadline) {
    const job = await client.getExecution(jobId);
    if (isTerminal(job.status)) {
      return job;
    }
    channel.appendLine(`… job ${jobId} is ${job.status}`);
    await new Promise((resolve) => setTimeout(resolve, 2000));
  }
  return undefined;
}

function showJob(channel: vscode.OutputChannel, label: string, job: JobStatus): void {
  if (job.result) {
    showResult(channel, label, job.result);
    return;
  }
  channel.appendLine(`── ${label} ──`);
  channel.appendLine(`job ${job.id} finished with status ${job.status}${job.error ? `: ${job.error}` : ''}`);
  channel.show(true);
}

function showSession(channel: vscode.OutputChannel, session: AgentSession): void {
  channel.appendLine(`── session ${session.title} (${session.id}) ──`);
  channel.appendLine(
    `status ${session.status} · ${session.executions_total} executions · ${session.model_calls_total} model calls`,
  );
  for (const message of session.messages) {
    channel.appendLine(`[${message.role}] ${message.content}`);
  }
  if (session.messages.length === 0) {
    channel.appendLine('(no messages yet — run the agent from the CLI: `cortexenv agent session run`)');
  }
  channel.show(true);
}

export function activate(context: vscode.ExtensionContext): void {
  const channel = vscode.window.createOutputChannel('CortexEnv');
  const statusBar = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 100);
  statusBar.command = 'cortexenv.showSession';

  function refreshStatusBar(): void {
    const id = context.workspaceState.get<string>(ACTIVE_SESSION_KEY);
    if (id) {
      statusBar.text = `$(comment-discussion) CortexEnv session ${id.slice(0, 8)}`;
      statusBar.tooltip = `Active CortexEnv agent session ${id} — click to view`;
      statusBar.show();
    } else {
      statusBar.hide();
    }
  }

  async function handleError(error: unknown): Promise<void> {
    const message = error instanceof Error ? error.message : String(error);
    void vscode.window.showErrorMessage(message);
    channel.appendLine(`error: ${message}`);
  }

  const runFile = vscode.commands.registerCommand('cortexenv.runFile', async () => {
    const editor = vscode.window.activeTextEditor;
    if (!editor) {
      void vscode.window.showWarningMessage('No file open to run in CortexEnv.');
      return;
    }
    const language = await pickLanguage(editor);
    if (!language) {
      return;
    }
    try {
      const result = await makeClient().execute(language, editor.document.getText());
      showResult(channel, `run ${editor.document.fileName} (${language})`, result);
    } catch (error) {
      await handleError(error);
    }
  });

  const runFileAsync = vscode.commands.registerCommand('cortexenv.runFileAsync', async () => {
    const editor = vscode.window.activeTextEditor;
    if (!editor) {
      void vscode.window.showWarningMessage('No file open to run in CortexEnv.');
      return;
    }
    const language = await pickLanguage(editor);
    if (!language) {
      return;
    }
    try {
      const client = makeClient();
      const jobId = await client.executeAsync(language, editor.document.getText());
      channel.appendLine(`queued ${editor.document.fileName} as job ${jobId}`);
      channel.show(true);
      const job = await pollExecution(client, jobId, channel);
      if (!job) {
        void vscode.window.showWarningMessage(`Job ${jobId} did not finish within 5 minutes.`);
        return;
      }
      showJob(channel, `async run ${editor.document.fileName}`, job);
    } catch (error) {
      await handleError(error);
    }
  });

  const runSelection = vscode.commands.registerCommand('cortexenv.runSelection', async () => {
    const editor = vscode.window.activeTextEditor;
    if (!editor) {
      void vscode.window.showWarningMessage('No editor open to run in CortexEnv.');
      return;
    }
    const language = await pickLanguage(editor);
    if (!language) {
      return;
    }
    const code = editor.selection.isEmpty
      ? editor.document.getText()
      : editor.document.getText(editor.selection);
    if (!code.trim()) {
      void vscode.window.showWarningMessage('Nothing to run — select code or open a non-empty file.');
      return;
    }
    try {
      const result = await makeClient().execute(language, code);
      showResult(channel, `run selection (${language})`, result);
    } catch (error) {
      await handleError(error);
    }
  });

  const showExecutions = vscode.commands.registerCommand('cortexenv.showExecutions', async () => {
    try {
      const { jobs } = await makeClient().listExecutions(20);
      if (jobs.length === 0) {
        void vscode.window.showInformationMessage('No executions yet.');
        return;
      }
      const picked = await vscode.window.showQuickPick(
        jobs.map((job) => ({
          label: `${job.id.slice(0, 8)} — ${job.status}`,
          description: job.result ? `exit ${job.result.exit_code}` : '',
          job,
        })),
        { placeHolder: 'Pick an execution to view' },
      );
      if (picked) {
        showJob(channel, `execution ${picked.job.id}`, picked.job);
      }
    } catch (error) {
      await handleError(error);
    }
  });

  const createSession = vscode.commands.registerCommand('cortexenv.createSession', async () => {
    const title = await vscode.window.showInputBox({
      placeHolder: 'Session title (optional)',
      prompt: 'Title for the new agent session',
    });
    if (title === undefined) {
      return;
    }
    try {
      const session = await makeClient().createSession(title || undefined);
      await context.workspaceState.update(ACTIVE_SESSION_KEY, session.id);
      refreshStatusBar();
      showSession(channel, session);
      void vscode.window.showInformationMessage(`Created CortexEnv session “${session.title}”.`);
    } catch (error) {
      await handleError(error);
    }
  });

  const listSessions = vscode.commands.registerCommand('cortexenv.listSessions', async () => {
    try {
      const sessions = await makeClient().listSessions();
      if (sessions.length === 0) {
        void vscode.window.showInformationMessage('No agent sessions yet.');
        return;
      }
      const picked = await vscode.window.showQuickPick(
        sessions.map((session) => ({
          label: session.title,
          description: `${session.status} · ${session.executions_total} executions`,
          detail: session.id,
          session,
        })),
        { placeHolder: 'Pick a session to view and make active' },
      );
      if (picked) {
        await context.workspaceState.update(ACTIVE_SESSION_KEY, picked.session.id);
        refreshStatusBar();
        showSession(channel, picked.session);
      }
    } catch (error) {
      await handleError(error);
    }
  });

  const showSessionCmd = vscode.commands.registerCommand('cortexenv.showSession', async () => {
    try {
      const client = makeClient();
      let id = context.workspaceState.get<string>(ACTIVE_SESSION_KEY);
      if (!id) {
        const sessions = await client.listSessions();
        if (sessions.length === 0) {
          void vscode.window.showInformationMessage('No agent sessions yet — create one first.');
          return;
        }
        const picked = await vscode.window.showQuickPick(
          sessions.map((session) => ({ label: session.title, detail: session.id, session })),
          { placeHolder: 'Pick a session to view' },
        );
        if (!picked) {
          return;
        }
        id = picked.session.id;
        await context.workspaceState.update(ACTIVE_SESSION_KEY, id);
        refreshStatusBar();
      }
      showSession(channel, await client.getSession(id));
    } catch (error) {
      await handleError(error);
    }
  });

  const clearSession = vscode.commands.registerCommand('cortexenv.clearSession', async () => {
    await context.workspaceState.update(ACTIVE_SESSION_KEY, undefined);
    refreshStatusBar();
    void vscode.window.showInformationMessage('Active CortexEnv session cleared.');
  });

  const runSession = vscode.commands.registerCommand('cortexenv.runSession', async () => {
    const id = context.workspaceState.get<string>(ACTIVE_SESSION_KEY);
    if (!id) {
      void vscode.window.showWarningMessage(
        'No active CortexEnv session — create one first (CortexEnv: Create Agent Session).',
      );
      return;
    }
    const task = await vscode.window.showInputBox({
      placeHolder: 'What should the agent do?',
      prompt: 'Task to run in the active agent session',
    });
    if (task === undefined || !task.trim()) {
      return;
    }
    try {
      const result = await makeClient().runSession(id, task.trim());
      channel.appendLine(`── agent run (${result.session.title}) ──`);
      channel.append(result.answer.endsWith('\n') ? result.answer : `${result.answer}\n`);
      channel.appendLine(
        `${result.iterations} iterations · ${result.repairs} repairs · ` +
          `${result.model_calls} model calls · ~${result.tokens_estimated} tokens` +
          `${result.partial ? ' · partial' : ''}${result.is_final ? '' : ' · not final'}`,
      );
      channel.show(true);
    } catch (error) {
      await handleError(error);
    }
  });

  context.subscriptions.push(
    channel,
    statusBar,
    runFile,
    runFileAsync,
    runSelection,
    showExecutions,
    createSession,
    listSessions,
    showSessionCmd,
    clearSession,
    runSession,
  );
  refreshStatusBar();
}

export function deactivate(): void {
  // Nothing to clean up: the output channel and status bar are disposed
  // with the extension context.
}
