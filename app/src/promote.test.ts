import { expect, test } from 'bun:test';

import type { Job } from './api';
import type { PromoteFields } from './promote';
import { canPromote, toPromote } from './promote';

function job(lane: string, cmd: string[], status: Job['status'] = 'succeeded'): Job {
  return {
    artifact: null,
    cancel_requested: false,
    cmd: ['/bin/launchbay', ...cmd],
    created_at: 0,
    cwd: '/w/helm',
    error: null,
    exit_code: 0,
    finished_at: 1,
    id: 1,
    lane,
    pid: null,
    scheduled_at: null,
    started_at: 0,
    status,
  };
}

const FIELDS: PromoteFields = { at: '', draft: false, from: 'internal', number: '', rollout: '', to: 'production' };
const upload = job('android-submit', ['run-submit', '--path', 'a.aab', '--profile', 'store']);

test('only finished uploads and promotes can be promoted', () => {
  expect(canPromote(upload)).toBe(true);
  expect(canPromote(job('ios-submit', ['run-promote', '--platform', 'ios', '--to', 'app-store']))).toBe(true);
  expect(canPromote(job('android-submit', ['run-submit'], 'failed'))).toBe(false);
  expect(canPromote(job('android', ['run-build', '--platform', 'android']))).toBe(false);
  expect(canPromote(job('android-submit', ['run-listing']))).toBe(false);
});

test('android: from a track, or a version code instead; rollout and draft are optional', () => {
  expect(toPromote(upload, 'android', { ...FIELDS, draft: true, rollout: '0.1' })).toEqual({
    at: '',
    from: 'internal',
    platform: 'android',
    profile: 'store',
    project: '/w/helm',
    rollout: 0.1,
    status: 'draft',
    to: 'production',
    version_code: undefined,
  });
  const byCode = toPromote(upload, 'android', { ...FIELDS, number: '42' });
  expect(byCode).toMatchObject({ from: undefined, version_code: 42 });
  expect(toPromote(upload, 'android', { ...FIELDS, rollout: 'ten percent' })).toBeTypeOf('string');
});

test('ios: App Review, with the newest build unless a number is given', () => {
  const review = job('ios-submit', ['run-submit', '--path', 'a.ipa']);
  expect(toPromote(review, 'ios', FIELDS)).toEqual({
    at: '',
    platform: 'ios',
    profile: 'production',
    project: '/w/helm',
    to: 'app-store',
    version_code: undefined,
  });
  expect(toPromote(review, 'ios', { ...FIELDS, number: '7' })).toMatchObject({ version_code: 7 });
});
