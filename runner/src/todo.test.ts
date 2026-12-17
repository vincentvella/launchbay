import { describe, expect, it } from 'bun:test';

import type { Readiness } from './api';
import { cell, listing, todos } from './todo';

const KEYSTORE = { code: 'signing', text: 'no upload keystore' };
const CERT = { code: 'signing', text: 'no Apple Distribution certificate' };

function readiness(over: Partial<Readiness> = {}): Readiness {
  return {
    apps: [],
    github: { gh: true, login: 'vincentvella', signing_in: null },
    missing: [],
    toolchain: { android_sdk: true, emulator: true, simulator: true, xcode: true },
    tools: { brew: true, bun: true, cocoapods: true, gh: true, node: true },
    uploads: { android: true, ios: true },
    ...over,
  };
}

describe('the grid', () => {
  it('says ready, or the one thing in the way', () => {
    expect(cell([])).toBe('ready');
    expect(cell([KEYSTORE])).toBe('needs keys');
    expect(cell([{ code: 'eas', text: '' }])).toBe('needs keys');
    expect(cell([{ code: 'android_sdk', text: '' }, KEYSTORE])).toBe('needs tools');
    expect(cell([{ code: 'folder', text: '' }])).toBe('missing');
  });
});

describe('the to-do list', () => {
  it('is empty when the Mac is ready', () => {
    expect(todos(readiness())).toEqual([]);
  });

  it('asks for keys once, naming every app that needs them', () => {
    const r = readiness({
      apps: [
        { android: [KEYSTORE], ios: [], key: 'github.com/v/caliburr', path: '/w/caliburr' },
        { android: [KEYSTORE], ios: [CERT], key: 'github.com/v/helm', path: '/w/helm' },
        { android: [], ios: [], key: 'github.com/v/done', path: '/w/done' },
      ],
    });
    expect(todos(r).map((t) => t.title)).toEqual(['Send signing keys for caliburr and helm']);
  });

  it('puts tools before GitHub before keys, and offers the button that fixes each', () => {
    const r = readiness({
      apps: [{ android: [KEYSTORE], ios: [], key: 'github.com/v/helm', path: '/w/helm' }],
      github: { gh: true, login: null, signing_in: null },
      tools: { brew: true, bun: true, cocoapods: false, gh: true, node: true },
    });
    expect(todos(r).map((t) => [t.title, t.action?.kind])).toEqual([
      ['Install build tools', 'install-tools'],
      ['Sign in to GitHub', 'sign-in'],
      ['Send signing keys for helm', undefined],
    ]);
  });

  it('shows the code while a GitHub sign-in waits', () => {
    const r = readiness({ github: { gh: true, login: null, signing_in: { Ok: { code: 'AB12-CD34', url: 'https://github.com/login/device' } } } });
    const [t] = todos(r);
    expect(t.title).toBe('Finish signing in to GitHub');
    expect(t.detail).toContain('AB12-CD34');
  });

  it("leaves your own apps alone while they set themselves up, and offers the rest", () => {
    const r = readiness({
      missing: [
        { auto: true, clone: '', error: null, key: 'github.com/v/mine', path: null },
        { auto: true, clone: '', error: 'git clone failed', key: 'github.com/v/broke', path: null },
        { auto: false, clone: '', error: null, key: 'github.com/o/theirs', path: null },
      ],
    });
    expect(todos(r).map((t) => [t.title, t.action?.kind])).toEqual([
      ['Set up broke again', 'clone'],
      ['Build theirs here', 'clone'],
    ]);
  });
});

describe('listing', () => {
  it('joins names the way a sentence does', () => {
    expect(listing(['a'])).toBe('a');
    expect(listing(['a', 'b'])).toBe('a and b');
    expect(listing(['a', 'b', 'c'])).toBe('a, b and c');
  });
});
