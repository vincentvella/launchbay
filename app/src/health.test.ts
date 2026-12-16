import { expect, test } from 'bun:test';

import { healthWarning, parseHealth } from './health';

test('reads the three counts', () => {
  expect(parseHealth('11 60 256\n')).toEqual({ files: 60, limit: 256, threads: 11 });
  expect(parseHealth('')).toBeNull();
  expect(parseHealth('11 lsof: not found 256')).toBeNull();
});

test('warns near the open-file limit or with too many threads, not before', () => {
  expect(healthWarning({ files: 60, limit: 256, threads: 11 })).toBeNull();
  expect(healthWarning({ files: 191, limit: 256, threads: 11 })).toBeNull();
  expect(healthWarning({ files: 192, limit: 256, threads: 11 })).toContain('192 files');
  expect(healthWarning({ files: 60, limit: 256, threads: 200 })).toContain('200 threads');
});
