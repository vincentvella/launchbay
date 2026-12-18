import type { RunnerStatus, SharedJob } from './api';
import type { JsUpdate } from './useJsUpdate';

/** `github.com/vincentvella/caliburr#apps/x` → `caliburr` (or `x` for a monorepo app). */
export function appName(key: string | undefined): string {
  if (!key) {
    return 'app';
  }
  const [repo, sub] = key.split('#');
  const last = (sub ?? repo).split('/').filter(Boolean).pop();
  return last ?? key;
}

/** What a shared job builds, in a line: `caliburr · Android · v1.3.0`. */
export function describeJob(job: SharedJob): string {
  const platform = job.needs.platform === 'ios' ? 'iOS' : 'Android';
  const what = `${appName(job.spec.app)} for ${platform}`;
  const at = job.spec.git_ref ? ` at ${job.spec.git_ref}` : '';
  return `${what}${at}${job.spec.submit ? ', uploaded' : ''}`;
}

/** Seconds as `4m 05s`, or `42s`. */
export function duration(seconds: number): string {
  const s = Math.max(0, Math.round(seconds));
  return s < 60 ? `${s}s` : `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, '0')}s`;
}

/** The last `n` lines of a log, without a trailing blank one. */
export function tail(log: string, n: number): string {
  return log.replace(/\n+$/, '').split('\n').slice(-n).join('\n');
}

/** The updater's state as a few words after the version; empty when there's nothing to say. */
export function updateText(update: RunnerStatus['update']): string {
  if (!update) {
    return '';
  }
  if (update.error) {
    return `Couldn't update: ${update.error}`;
  }
  if (update.installing) {
    return `Updating to ${update.latest}…`;
  }
  if (update.waiting && update.latest) {
    return `${update.latest} installs once the build finishes`;
  }
  return '';
}

/** The JavaScript update running, and one waiting for the window to reopen; empty when neither. */
export function jsUpdateText({ running, staged }: JsUpdate): string {
  const parts = [];
  if (running) {
    parts.push(`JavaScript update ${running.id}`);
  }
  if (staged) {
    parts.push(`update ${staged.id} ready: reopen this window to use it`);
  }
  return parts.join('. ');
}
