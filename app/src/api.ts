import { addExitListener, addOutputListener, spawn } from 'basalt-subprocess';

export const PORT = 7717;
const BASE = `http://127.0.0.1:${PORT}`;

export type JobStatus = 'canceled' | 'failed' | 'queued' | 'running' | 'succeeded';

/** Mirrors the daemon's `Job` (src/db.rs). Times are unix seconds. */
export interface Job {
  artifact: string | null;
  cancel_requested: boolean;
  cmd: string[];
  created_at: number;
  cwd: string;
  error: string | null;
  exit_code: number | null;
  finished_at: number | null;
  id: number;
  lane: string;
  pid: number | null;
  scheduled_at: number | null;
  started_at: number | null;
  status: JobStatus;
}

export type DaemonEvent = { job: Job; type: 'job' } | { jobs: Job[]; type: 'snapshot' };
export type LogEvent = { data: string; id: number; type: 'log' } | { job: Job; type: 'end' };

export interface NewBuild {
  apk: boolean;
  at: string;
  platform: 'all' | 'android' | 'ios';
  profile: string;
  project: string;
  simulator: boolean;
  submit: boolean;
}

export class ApiError extends Error {}

/** The daemon's response body when a request fails is a plain-text explanation. */
async function request<T>(token: string, method: 'GET' | 'POST', path: string, body?: unknown): Promise<T> {
  const res = await fetch(`${BASE}${path}`, {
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

export function queueBuild(token: string, build: NewBuild): Promise<Job[]> {
  return request(token, 'POST', '/builds', build);
}

export function queueSubmit(token: string, job: number): Promise<Job> {
  return request(token, 'POST', '/submits', { job });
}

export function cancelJob(token: string, id: number): Promise<Job> {
  return request(token, 'POST', `/jobs/${id}/cancel`);
}

export function retryJob(token: string, id: number): Promise<Job> {
  return request(token, 'POST', `/jobs/${id}/retry`);
}

/** WebSocket URL; the token goes in the query because RN's WebSocket can't be relied on for headers. */
export function socketUrl(token: string, path: string): string {
  return `ws://127.0.0.1:${PORT}${path}?token=${token}`;
}

/**
 * Reads the daemon's token from ~/.launchbay/token. JS has no file access here, so this asks the
 * shell. Output and exit can arrive before `spawn` resolves with the pid, so both are buffered by pid.
 */
export function readToken(): Promise<string> {
  return new Promise((resolve, reject) => {
    const output = new Map<number, string>();
    const exits = new Map<number, number>();
    let pid: number | null = null;

    function settle(): void {
      if (pid === null || !exits.has(pid)) {
        return;
      }
      outputSub.remove();
      exitSub.remove();
      const token = output.get(pid)?.trim() ?? '';
      if (exits.get(pid) === 0 && token) {
        resolve(token);
      } else {
        reject(new ApiError('no token at ~/.launchbay/token; has `launchbay daemon` run yet?'));
      }
    }

    const outputSub = addOutputListener((e) => {
      if (e.stream === 'stdout') {
        output.set(e.pid, (output.get(e.pid) ?? '') + e.data);
      }
    });
    const exitSub = addExitListener((e) => {
      exits.set(e.pid, e.code);
      settle();
    });
    spawn({ command: 'cat "$HOME/.launchbay/token"' }).then(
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
