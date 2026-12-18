import { describe, expect, it } from 'bun:test';

import { appName, describeJob, duration, jsUpdateText, tail, updateText } from './format';

describe('format', () => {
  it('names an app by its repo, or its subfolder in a monorepo', () => {
    expect(appName('github.com/vincentvella/caliburr')).toBe('caliburr');
    expect(appName('github.com/a/mono#apps/mobile')).toBe('mobile');
    expect(appName(undefined)).toBe('app');
  });

  it('describes a shared job in one line', () => {
    const job = {
      error: null,
      finished: null,
      id: 3,
      needs: { caps: [], platform: 'android' },
      pin: null,
      runner: null,
      spec: { app: 'github.com/a/caliburr', git_ref: 'v1.3.0', submit: true },
      started: null,
      status: 'queued',
    };
    expect(describeJob(job)).toBe('caliburr for Android at v1.3.0, uploaded');
  });

  it('formats durations and log tails', () => {
    expect(duration(42)).toBe('42s');
    expect(duration(245)).toBe('4m 05s');
    expect(tail('a\nb\nc\n\n', 2)).toBe('b\nc');
  });
});

it('says what the updater is doing, and nothing when up to date', () => {
  expect(updateText(null)).toBe('');
  expect(updateText({ current: '0.3.3', latest: '0.3.3' })).toBe('');
  expect(updateText({ current: '0.3.2', installing: true, latest: '0.3.3' })).toBe('Updating to 0.3.3…');
  expect(updateText({ current: '0.3.2', latest: '0.3.3', waiting: 'for the build to finish' })).toBe('0.3.3 installs once the build finishes');
  expect(updateText({ current: '0.3.2', error: 'no network' })).toBe("Couldn't update: no network");
});

it('says which JavaScript update runs, and when one is waiting for a reopen', () => {
  expect(jsUpdateText({ running: null, staged: null })).toBe('');
  expect(jsUpdateText({ running: { id: 'a1', published: 1 }, staged: null })).toBe('JavaScript update a1');
  expect(jsUpdateText({ running: null, staged: { id: 'b2', published: 2 } })).toBe('update b2 ready: reopen this window to use it');
});
