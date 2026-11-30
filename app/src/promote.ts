import type { Job, NewPromote, Platform } from './api';
import { argAfter } from './format';

export interface PromoteFields {
  at: string;
  draft: boolean;
  from: string;
  number: string;
  rollout: string;
  to: string;
}

export function platformOf(job: Job): Platform | null {
  const platform = job.lane.replace(/-submit$/, '');
  return platform === 'android' || platform === 'ios' ? platform : null;
}

/** A store upload or an earlier promote, which a promote naturally follows. */
export function canPromote(job: Job): boolean {
  return job.status === 'succeeded' && ['run-promote', 'run-submit'].includes(job.cmd[1]) && !!platformOf(job);
}

/** Empty, or the number the field holds; NaN when it holds something else. */
function optionalNumber(text: string): number | undefined {
  return text.trim() ? Number(text) : undefined;
}

export function toPromote(job: Job, platform: Platform, f: PromoteFields): NewPromote | string {
  const number = optionalNumber(f.number);
  const rollout = optionalNumber(f.rollout);
  if (Number.isNaN(number) || Number.isNaN(rollout)) {
    return platform === 'ios' ? 'Build number must be a number' : 'Version code and rollout must be numbers';
  }
  const base = { at: f.at, platform, profile: argAfter(job.cmd, '--profile') || 'production', project: job.cwd };
  if (platform === 'ios') {
    return { ...base, to: 'app-store', version_code: number };
  }
  return {
    ...base,
    from: number === undefined ? f.from.trim() : undefined,
    rollout,
    status: f.draft ? 'draft' : undefined,
    to: f.to.trim(),
    version_code: number,
  };
}
