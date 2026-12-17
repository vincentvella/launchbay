import { addExitListener, addOutputListener, spawn } from 'basalt-subprocess';

import { shellQuote } from './shell';

// shortcut: runShell, readToken, bundledCli and installService are copied from ../app/src/api.ts;
// share them once a third app needs them.

/** Set by readToken from LAUNCHBAY_PORT, like the CLI; 7717 by default. */
let port = 7717;
const base = (): string => `http://127.0.0.1:${port}`;

export class ApiError extends Error {}

export interface ShellResult {
  code: number;
  stderr: string;
  stdout: string;
}

/** The daemon's response body when a request fails is a plain-text explanation. */
async function request<T>(token: string, method: 'GET' | 'POST', path: string, body?: unknown): Promise<T> {
  const res = await fetch(`${base()}${path}`, {
    body: body === undefined ? undefined : JSON.stringify(body),
    headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
    method,
  });
  const text = await res.text();
  if (!res.ok) {
    throw new ApiError(text || `HTTP ${res.status}`);
  }
  return JSON.parse(text);
}

/** Mirrors the fields of the daemon's `Job` (src/db.rs) this app shows. */
export interface LocalJob {
  cmd: string[];
  cwd: string;
  id: number;
  started_at: number | null;
  status: string;
}

/** Mirrors /runner/status (src/daemon.rs). */
export interface RunnerStatus {
  building: { job: LocalJob; remote: number }[];
  joining: { code: string; name: string; status: 'waiting'; url: string } | { error: string; status: 'failed' } | null;
  paused: boolean;
  queue: { kind: string; name: string; url: string } | null;
  /** The updater's last check (src/update.rs); null when not running from the Runner app or not checked yet. */
  update: { current: string; error?: string; installing?: boolean; latest?: string; waiting?: string } | null;
  version: string;
}

/** Something in the way of building an app on one platform (runner::issues in src/runner.rs). */
export interface Issue {
  code: string;
  text: string;
}

export interface AppReadiness {
  android: Issue[];
  ios: Issue[];
  key: string;
  path: string;
}

/** Mirrors runner::readiness (src/runner.rs). */
export interface Readiness {
  apps: AppReadiness[];
  /** Apps on the queue this Mac doesn't build: suggestions, adopted only by the person's click. */
  missing: { auto: boolean; clone: string; error: string | null; key: string; path: string | null }[];
  /** Absent from a service older than 0.3.3. */
  github?: {
    gh: boolean;
    login: string | null;
    signing_in: { Err: string } | { Ok: { code: string; url: string } } | null;
  };
  toolchain: { android_sdk: boolean; emulator: boolean; simulator: boolean; xcode: boolean };
  tools: { brew: boolean; bun: boolean; cocoapods: boolean; gh: boolean; node: boolean };
  uploads: { android: boolean; ios: boolean };
}

/** A job on the shared queue (queue/src/index.ts), as this app reads it. */
export interface SharedJob {
  error: string | null;
  finished: number | null;
  id: number;
  needs: { caps: string[]; platform: string };
  pin: string | null;
  runner: string | null;
  spec: { app?: string; git_ref?: string; submit?: boolean };
  started: number | null;
  status: string;
}

export interface QueueView {
  name: string;
  recent: SharedJob[];
  upcoming: SharedJob[];
}

export interface Imported {
  app: string;
  files: string[];
  restarting: boolean;
  secrets: string[];
  store: string[];
}

export const runnerStatus = (token: string): Promise<RunnerStatus> => request(token, 'GET', '/runner/status');
export const readiness = (token: string): Promise<Readiness> => request(token, 'GET', '/runner/readiness');
export const queueView = (token: string): Promise<QueueView> => request(token, 'GET', '/runner/queue');
export const join = (token: string, url: string, name: string): Promise<{ code: string }> =>
  request(token, 'POST', '/runner/join', { name, url });
/** Starts signing this Mac in to GitHub: the one-time code, and where to enter it. */
export const githubLogin = (token: string): Promise<{ code: string; url: string }> =>
  request(token, 'POST', '/runner/github-login');
export const adoptApp = (token: string, key: string): Promise<{ path: string }> =>
  request(token, 'POST', '/runner/adopt', { key });
export const cloneApp = (token: string, key: string): Promise<{ path: string }> =>
  request(token, 'POST', '/runner/clone', { key });
export const importFile = (token: string, path: string, passphrase: string): Promise<Imported> =>
  request(token, 'POST', '/runner/import', { passphrase, path });
/** Installs the build tools this Mac lacks with Homebrew; the job's id, or null when nothing was missing. */
export const installTools = (token: string): Promise<{ job: number | null }> => request(token, 'POST', '/runner/install-tools');
export const setPaused = (token: string, paused: boolean): Promise<{ paused: boolean }> =>
  request(token, 'POST', '/runner/pause', { paused });

/** A local job's whole log; the daemon serves it as plain text. */
export async function jobLog(token: string, id: number): Promise<string> {
  const res = await fetch(`${base()}/jobs/${id}/log`, { headers: { Authorization: `Bearer ${token}` } });
  return res.ok ? res.text() : '';
}

/** Runs a shell command line to the end and collects its output. */
export function runShell(command: string): Promise<ShellResult> {
  return new Promise((resolve, reject) => {
    const out = new Map<number, { stderr: string; stdout: string }>();
    const exits = new Map<number, number>();
    let pid: number | null = null;

    function settle(): void {
      if (pid === null || !exits.has(pid)) {
        return;
      }
      outputSub.remove();
      exitSub.remove();
      const { stderr, stdout } = out.get(pid) ?? { stderr: '', stdout: '' };
      resolve({ code: exits.get(pid) ?? -1, stderr, stdout });
    }

    const outputSub = addOutputListener((e) => {
      const seen = out.get(e.pid) ?? { stderr: '', stdout: '' };
      out.set(e.pid, { ...seen, [e.stream]: seen[e.stream] + e.data });
    });
    const exitSub = addExitListener((e) => {
      exits.set(e.pid, e.code);
      settle();
    });
    spawn({ command }).then(
      (started) => {
        pid = started;
        settle();
      },
      (error: unknown) => {
        outputSub.remove();
        exitSub.remove();
        reject(error instanceof Error ? error : new ApiError(String(error)));
      },
    );
  });
}

export async function readToken(): Promise<string> {
  // The same LAUNCHBAY_PORT / LAUNCHBAY_HOME the CLI reads.
  const { code, stdout } = await runShell('echo "${LAUNCHBAY_PORT:-7717}"; cat "${LAUNCHBAY_HOME:-$HOME/.launchbay}/token"');
  const [portLine = '', token = ''] = stdout.trim().split('\n');
  port = Number(portLine) || port;
  if (code !== 0 || !token) {
    throw new ApiError('no launchbay token yet');
  }
  return token;
}

/** The launchbay command this app carries (basalt.resources in app.json). */
export async function bundledCli(resources: string): Promise<string | null> {
  const cli = `${resources}/bin/launchbay`;
  const { code } = await runShell(`test -x ${shellQuote(cli)}`);
  return code === 0 ? cli : null;
}

/**
 * Runs `launchbay service install` from the user's login shell, so the daemon gets the PATH,
 * JAVA_HOME and ANDROID_HOME builds need; the app itself has macOS's bare GUI environment.
 */
export function installService(cli: string): Promise<ShellResult> {
  return runShell(`exec "\${SHELL:-/bin/zsh}" -ilc '"$0" service install' ${shellQuote(cli)}`);
}

/** This Mac's local host name, as a queue name: lowercase letters, digits and -. */
export async function hostName(): Promise<string> {
  const { stdout } = await runShell('scutil --get LocalHostName');
  return (
    stdout
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9-]/g, '-')
      .slice(0, 40) || 'mac'
  );
}
