import type { Job } from './api';
import { describeJob, projectName } from './format';

/** One kind of build (project, platform, profile, --simulator/--apk) and how its recent runs went. */
export interface BuildStats {
  key: string;
  project: string;
  label: string;
  /** Finished runs, oldest first, at most RECENT of them. */
  runs: Job[];
  succeeded: number;
  failed: number;
  medianSeconds: number | null;
  lastSeconds: number | null;
  lastFinishedAt: number;
  /** ccache hit rate (0 to 1) of the newest successful run that recorded one. */
  ccacheHitRate: number | null;
}

export const RECENT = 20;

function seconds(job: Job): number {
  return (job.finished_at ?? 0) - (job.started_at ?? 0);
}

/** Hits over all cached compiles, or null when the job recorded none. */
export function ccacheHitRate(job: Job): number | null {
  const hits = job.ccache_hits ?? 0;
  const total = hits + (job.ccache_misses ?? 0);
  return total ? hits / total : null;
}

function median(values: number[]): number | null {
  if (!values.length) {
    return null;
  }
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 ? sorted[mid] : Math.round((sorted[mid - 1] + sorted[mid]) / 2);
}

/** `--submit` only queues an upload afterwards; the build itself is the same. */
function kind(job: Job): string {
  return describeJob({ ...job, cmd: job.cmd.filter((a) => a !== '--submit') });
}

function isFinishedBuild(job: Job): boolean {
  return job.cmd[1] === 'run-build' && !!job.started_at && !!job.finished_at && job.status !== 'canceled';
}

/**
 * Finished, non-canceled build jobs grouped by what they build, most recently built first.
 * Durations count only successful runs: a failure's time says where it broke, not how long a build takes.
 */
export function buildStats(jobs: Job[]): BuildStats[] {
  const groups = new Map<string, Job[]>();
  for (const job of jobs) {
    if (!isFinishedBuild(job)) {
      continue;
    }
    const key = `${job.cwd}\n${kind(job)}`;
    groups.set(key, [...(groups.get(key) ?? []), job]);
  }
  const stats: BuildStats[] = [];
  for (const [key, group] of groups) {
    const runs = [...group].sort((a, b) => a.id - b.id).slice(-RECENT);
    const ok = runs.filter((j) => j.status === 'succeeded');
    const last = runs[runs.length - 1];
    const withCcache = ok.filter((j) => ccacheHitRate(j) !== null);
    stats.push({
      ccacheHitRate: withCcache.length ? ccacheHitRate(withCcache[withCcache.length - 1]) : null,
      failed: runs.length - ok.length,
      key,
      label: kind(last),
      lastFinishedAt: last.finished_at ?? 0,
      lastSeconds: ok.length ? seconds(ok[ok.length - 1]) : null,
      medianSeconds: median(ok.map(seconds)),
      project: projectName(last),
      runs,
      succeeded: ok.length,
    });
  }
  return stats.sort((a, b) => b.lastFinishedAt - a.lastFinishedAt);
}
