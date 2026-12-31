import { expect, test } from 'bun:test';

import { requestEvent } from './requestEvent';

test('counts what was asked for, never which app or what was typed', () => {
  const typed = { notes: 'secret', profile: 'secret', project: '/Users/sam/secret', to: 'secret' };
  expect(requestEvent('/builds', { ...typed, platform: 'ios', release: false, simulator: false, submit: true })).toEqual([
    'build queued',
    { platform: 'ios', release: false, simulator: false, submit: true },
  ]);
  expect(requestEvent('/promotes', { ...typed, platform: 'android' })).toEqual(['promote queued', { platform: 'android' }]);
  expect(requestEvent('/queue/approve', { code: 'secret', send: ['secret'] })).toEqual(['mac approved']);
  expect(requestEvent('/app/export', typed)).toBeNull();
  expect(requestEvent('/jobs/3/cancel', undefined)).toBeNull();
});
