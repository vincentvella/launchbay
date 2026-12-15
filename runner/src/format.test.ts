import { describe, expect, it } from 'bun:test';

import { appName, describeJob, duration, tail } from './format';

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
    expect(describeJob(job)).toBe('caliburr · Android · v1.3.0 · upload');
  });

  it('formats durations and log tails', () => {
    expect(duration(42)).toBe('42s');
    expect(duration(245)).toBe('4m 05s');
    expect(tail('a\nb\nc\n\n', 2)).toBe('b\nc');
  });
});
