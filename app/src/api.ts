import { addExitListener, addOutputListener, spawn } from 'basalt-subprocess';

import { requestEvent } from './requestEvent';
import { shellQuote } from './shell';
import { capture } from './usage';

/** Set by readToken from LAUNCHBAY_PORT, like the CLI; 7717 by default. */
let port = 7717;
const base = (): string => `http://127.0.0.1:${port}`;

export type JobStatus = 'canceled' | 'failed' | 'queued' | 'running' | 'succeeded';

/** Mirrors the daemon's `Job` (src/db.rs). Times are unix seconds. */
export interface Job {
  artifact: string | null;
  cancel_requested: boolean;
  /** Set on Android builds when ccache ran: native compiles served from the cache, and run fresh. */
  ccache_hits?: number | null;
  ccache_misses?: number | null;
  /** Expo builds: the native fingerprint, and the runtime version expo-updates resolved. */
  fingerprint?: string | null;
  runtime_version?: string | null;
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
  /** Release notes for the uploads `submit` queues; the daemon ignores them when blank. */
  notes: string;
  notes_language: string;
  platform: 'all' | 'android' | 'ios';
  profile: string;
  project: string;
  /** Build only when the native layer changed since a successful build, else publish an OTA update. */
  release: boolean;
  simulator: boolean;
  submit: boolean;
}

export class ApiError extends Error {}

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
  const event = method === 'POST' && requestEvent(path, body);
  if (event) {
    capture(...event);
  }
  return JSON.parse(text);
}

export function queueBuild(token: string, build: NewBuild): Promise<Job[]> {
  return request(token, 'POST', '/builds', build);
}

export function queueSubmit(token: string, job: number, notes?: { language: string; notes: string }): Promise<Job> {
  return request(token, 'POST', '/submits', { job, notes: notes?.notes, notes_language: notes?.language });
}

export type Platform = 'android' | 'ios';

/** Mirrors the daemon's `NewPromote` (PromoteArgs in src/submit.rs, plus `at`). */
export interface NewPromote {
  at: string;
  from?: string;
  platform: Platform;
  profile: string;
  project: string;
  rollout?: number;
  status?: string;
  to: string;
  version_code?: number;
}

export function queuePromote(token: string, promote: NewPromote): Promise<Job> {
  return request(token, 'POST', '/promotes', promote);
}

/** Mirrors the daemon's `Listing` (src/db.rs): one locale's store listing at one moment. */
export interface Listing {
  created_at: number;
  fields: Record<string, string>;
  id: number;
  /** Image type to the sha256 of a file in the daemon's blob store. */
  images: Record<string, string>;
  job_id: number | null;
  locale: string;
  platform: Platform;
  project: string;
  source: 'edited' | 'pulled' | 'pushed';
}

export function listListings(token: string, project: string, platform: Platform): Promise<Listing[]> {
  return request(token, 'GET', `/listings?project=${encodeURIComponent(project)}&platform=${platform}`);
}

export function saveListing(
  token: string,
  edit: Pick<Listing, 'fields' | 'images' | 'locale' | 'platform' | 'project'>,
): Promise<Listing> {
  return request(token, 'POST', '/listings', edit);
}

export function queueListing(
  token: string,
  action: 'pull' | 'push',
  job: { ids?: number[]; platform: Platform; project: string },
): Promise<Job> {
  return request(token, 'POST', `/listings/${action}`, job);
}

/** Apps with jobs or listings whose folders still exist, most recently used first, minus hidden ones. */
export function listProjects(token: string): Promise<string[]> {
  return request(token, 'GET', '/projects');
}

/** Takes an app out of the picker until it gets a new job. */
export async function hideProject(token: string, project: string): Promise<void> {
  await request(token, 'POST', '/projects/hide', { project });
}

/** Queues `launchbay screenshots` for one platform; the app's launchbay.json says what to capture. */
export async function queueScreenshots(token: string, project: string, platform: Platform): Promise<Job[]> {
  return request(token, 'POST', '/screenshots', { platform, project });
}

export async function importImage(token: string, path: string): Promise<string> {
  const { hash } = await request<{ hash: string }>(token, 'POST', '/blobs/import', { path });
  return hash;
}

/** Image URLs carry the token in the query: an <Image> can't send headers. */
export function blobUrl(token: string, hash: string): string {
  return `${base()}/blobs/${hash}?token=${token}`;
}

export function iconUrl(token: string, project: string): string {
  return `${base()}/icon?project=${encodeURIComponent(project)}&token=${token}`;
}

/** This Mac's link to a shared build queue (src/daemon.rs runner_status); null when it has none. */
export async function queueLink(token: string): Promise<{ kind: string; name: string; url: string } | null> {
  const status = await request<{ queue: { kind: string; name: string; url: string } | null }>(token, 'GET', '/runner/status');
  return status.queue;
}

/** One app's signing files, secrets and store keys, written to the Desktop for a build Mac. */
export interface Exported {
  files: number;
  passphrase: string;
  path: string;
  secrets: number;
  store: boolean;
}

export function exportApp(token: string, project: string): Promise<Exported> {
  return request(token, 'POST', '/app/export', { project });
}

/** A Mac asking to join this Mac's shared queue, with the code it shows (src/runner.rs). */
export interface PendingJoin {
  code: string;
  expires: number;
  kind: 'client' | 'runner';
  name: string;
}

/** Empty when this Mac isn't on a queue. */
export function listJoins(token: string): Promise<PendingJoin[]> {
  return request(token, 'GET', '/queue/joins');
}

/** Approves a waiting Mac; `send` names the apps (their folders) whose keys go to it, encrypted for it alone. */
export function approveJoin(token: string, code: string, send: string[] = []): Promise<{ kind: string; name: string; sent: string[] }> {
  return request(token, 'POST', '/queue/approve', { code, send });
}

/** A build Mac on this Mac's queue (GET /queue/runners in src/daemon.rs). */
export interface BuildMac {
  /** Whether it joined with a key app keys can be encrypted to (Launchbay 0.3.2 or later). */
  can_receive: boolean;
  caps: string[];
  name: string;
  online: boolean;
  version: string | null;
}

export function listBuildMacs(token: string): Promise<BuildMac[]> {
  return request(token, 'GET', '/queue/runners');
}

/** Asks a build Mac to look for a newer Launchbay now (within five minutes) rather than in six hours. */
export function updateBuildMac(token: string, name: string): Promise<{ requested: string }> {
  return request(token, 'POST', `/queue/runners/${encodeURIComponent(name)}/update`);
}

/** Sends the apps' keys (their folders) to a build Mac already on the queue, encrypted for it alone. */
export function sendKeys(token: string, name: string, send: string[]): Promise<{ sent: string[] }> {
  return request(token, 'POST', '/queue/send', { name, send });
}

/** The apps whose keys this Mac could send a joining one. */
export function listSendable(token: string): Promise<{ name: string; project: string }[]> {
  return request(token, 'GET', '/queue/sendable');
}

export function cancelJob(token: string, id: number): Promise<Job> {
  return request(token, 'POST', `/jobs/${id}/cancel`);
}

export function retryJob(token: string, id: number): Promise<Job> {
  return request(token, 'POST', `/jobs/${id}/retry`);
}

/** WebSocket URL; the token goes in the query because RN's WebSocket can't be relied on for headers. */
export function socketUrl(token: string, path: string): string {
  return `ws://127.0.0.1:${port}${path}?token=${token}`;
}

/**
 * Reads the daemon's token from ~/.launchbay/token. JS has no file access here, so this asks the
 * shell. Output and exit can arrive before `spawn` resolves with the pid, so both are buffered by pid.
 */
export interface ShellResult {
  code: number;
  stderr: string;
  stdout: string;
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
  // The same LAUNCHBAY_PORT / LAUNCHBAY_HOME the CLI reads, so the app can follow a second daemon.
  const { code, stdout } = await runShell('echo "${LAUNCHBAY_PORT:-7717}"; cat "${LAUNCHBAY_HOME:-$HOME/.launchbay}/token"');
  // First line is the port, the rest the token.
  const [portLine = '', token = ''] = stdout.trim().split('\n');
  port = Number(portLine) || port;
  if (code !== 0 || !token) {
    throw new ApiError('no launchbay token yet; has `launchbay daemon` run?');
  }
  return token;
}

/** The launchbay CLI a packaged app carries (basalt.resources in app.json), if this is one. */
export async function bundledCli(resources: string): Promise<string | null> {
  const cli = `${resources}/bin/launchbay`;
  const { code } = await runShell(`test -x ${shellQuote(cli)}`);
  return code === 0 ? cli : null;
}

/**
 * Runs `launchbay service install` from the user's own login shell, so the agent captures the
 * PATH, JAVA_HOME and LAUNCHBAY_* their builds need; the app itself has macOS's bare GUI
 * environment, which is why it can't start the daemon directly.
 */
export function installService(cli: string): Promise<ShellResult> {
  return runShell(`exec "\${SHELL:-/bin/zsh}" -ilc '"$0" service install' ${shellQuote(cli)}`);
}
