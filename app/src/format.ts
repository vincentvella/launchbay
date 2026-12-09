import type { Job } from './api';

export function argAfter(cmd: string[], flag: string): string {
  const i = cmd.indexOf(flag);
  return i >= 0 ? (cmd[i + 1] ?? '') : '';
}

function basename(path: string): string {
  return path.split('/').pop() ?? path;
}

/** Same wording as the CLI's display_cmd: build and submit jobs read as what they do. */
export function describeJob(job: Job): string {
  const { cmd } = job;
  if (cmd[1] === 'run-build') {
    const flags = cmd.filter((a) => a === '--simulator' || a === '--apk' || a === '--submit').join(' ');
    const ref = argAfter(cmd, '--git-ref');
    const verb = cmd.includes('--release') ? 'release' : 'build';
    return `${verb} ${argAfter(cmd, '--platform')}${ref ? ` at ${ref}` : ''} (${argAfter(cmd, '--profile')}) ${flags}`.trim();
  }
  if (cmd[1] === 'run-promote') {
    const rollout = argAfter(cmd, '--rollout');
    return `promote ${argAfter(cmd, '--platform')} to ${argAfter(cmd, '--to')}${rollout ? ` at ${rollout}` : ''} (${argAfter(cmd, '--profile')})`;
  }
  if (cmd[1] === 'run-listing') {
    return `${argAfter(cmd, '--action')} ${argAfter(cmd, '--platform')} listing (${argAfter(cmd, '--profile')})`;
  }
  if (cmd[1] === 'run-screenshots') {
    return `screenshots ${argAfter(cmd, '--platform')} (${argAfter(cmd, '--locale')})`;
  }
  if (cmd[1] === 'run-submit') {
    return `submit ${basename(argAfter(cmd, '--path'))} (${argAfter(cmd, '--profile')})`;
  }
  return cmd.join(' ');
}

export function projectName(job: Job): string {
  return basename(job.cwd);
}

// Hermes ignores toLocaleTimeString's options and always prints seconds, so format by hand.
function clock(seconds: number): string {
  const d = new Date(seconds * 1000);
  return `${d.getHours()}:${String(d.getMinutes()).padStart(2, '0')}`;
}

export function duration(seconds: number): string {
  const m = Math.floor(seconds / 60);
  const s = seconds % 60;
  return m ? `${m}m ${s}s` : `${s}s`;
}

export function describeWhen(job: Job, now: number): string {
  if (job.status === 'queued') {
    return job.scheduled_at && job.scheduled_at > now ? `at ${clock(job.scheduled_at)}` : 'waiting';
  }
  if (!job.started_at) {
    return '';
  }
  return duration((job.finished_at ?? now) - job.started_at);
}

/** A build job's artifact that a store would accept (not a simulator .app). */
export function isSubmittable(job: Job): boolean {
  return job.status === 'succeeded' && !!job.artifact && /\.(aab|apk|ipa)$/.test(job.artifact);
}
