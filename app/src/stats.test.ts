import { expect, test } from 'bun:test';

import type { Job, JobStatus } from './api';
import { buildStats, RECENT } from './stats';

let nextId = 1;

function job(cwd: string, platform: string, status: JobStatus, secs: number, extra: string[] = []): Job {
  const id = nextId++;
  return {
    artifact: null,
    cancel_requested: false,
    cmd: ['/bin/launchbay', 'run-build', '--platform', platform, '--profile', 'production', ...extra],
    created_at: id * 1000,
    cwd,
    error: null,
    exit_code: null,
    finished_at: id * 1000 + secs,
    id,
    lane: platform,
    pid: null,
    scheduled_at: null,
    started_at: id * 1000,
    status,
  };
}

test('groups builds by project and kind, newest group first, timing only successes', () => {
  const jobs = [
    job('/w/helm', 'android', 'succeeded', 184),
    job('/w/helm', 'android', 'failed', 20),
    job('/w/helm', 'android', 'succeeded', 74),
    job('/w/helm', 'android', 'succeeded', 80, ['--submit']),
    job('/w/helm', 'android', 'canceled', 5),
    job('/w/helm', 'android', 'succeeded', 70, ['--apk']),
    job('/w/cue', 'ios', 'succeeded', 300),
    { ...job('/w/cue', 'ios', 'running', 0), finished_at: null },
    { ...job('/w/cue', 'ios', 'succeeded', 1), cmd: ['bunx', 'expo', 'prebuild'] },
  ];
  const stats = buildStats(jobs);
  expect(stats.map((s) => `${s.project}: ${s.label}`)).toEqual([
    'cue: build ios (production)',
    'helm: build android (production) --apk',
    'helm: build android (production)',
  ]);
  const aab = stats[2];
  expect(aab.runs.map((j) => j.status)).toEqual(['succeeded', 'failed', 'succeeded', 'succeeded']);
  expect([aab.succeeded, aab.failed]).toEqual([3, 1]);
  expect(aab.medianSeconds).toBe(80);
  expect(aab.lastSeconds).toBe(80);
});

test('keeps only the most recent runs', () => {
  const jobs = Array.from({ length: RECENT + 5 }, (_, i) => job('/w/helm', 'ios', 'succeeded', i + 1));
  const [stats] = buildStats(jobs);
  expect(stats.runs).toHaveLength(RECENT);
  expect(stats.runs[0].id).toBe(jobs[5].id);
  expect(stats.medianSeconds).toBe(16);
});

test('a kind that never succeeded has no timing', () => {
  const [stats] = buildStats([job('/w/helm', 'ios', 'failed', 10)]);
  expect([stats.medianSeconds, stats.lastSeconds, stats.failed]).toEqual([null, null, 1]);
});

test('ccache hit rate comes from the newest successful run that recorded one', () => {
  const jobs = [
    { ...job('/w/helm', 'android', 'succeeded', 184), ccache_hits: 30, ccache_misses: 70 },
    { ...job('/w/helm', 'android', 'succeeded', 74), ccache_hits: 99, ccache_misses: 1 },
    { ...job('/w/helm', 'android', 'failed', 20), ccache_hits: 0, ccache_misses: 5 },
    job('/w/helm', 'android', 'succeeded', 70),
    job('/w/cue', 'ios', 'succeeded', 300),
  ];
  const [cue, helm] = buildStats(jobs);
  expect(helm.ccacheHitRate).toBe(0.99);
  expect(cue.ccacheHitRate).toBeNull();
});
