import type { Issue, Readiness } from './api';
import { appName } from './format';

/** One app on one platform, as the grid shows it. */
export type Cell = 'missing' | 'needs keys' | 'needs tools' | 'ready';

export function cell(issues: Issue[]): Cell {
  if (!issues.length) {
    return 'ready';
  }
  if (issues.some((i) => i.code === 'folder')) {
    return 'missing';
  }
  if (issues.some((i) => i.code === 'xcode' || i.code === 'android_sdk' || i.code === 'remote')) {
    return 'needs tools';
  }
  return 'needs keys';
}

/** What a to-do's button does. */
export type TodoAction =
  | { kind: 'adopt'; key: string }
  | { kind: 'clone'; key: string }
  | { kind: 'install-tools' }
  | { kind: 'open-github'; url: string }
  | { kind: 'sign-in' };

export interface Todo {
  action?: TodoAction;
  detail?: string;
  id: string;
  title: string;
}

/** "a", "a and b", "a, b and c". */
export function listing(names: string[]): string {
  if (names.length < 2) {
    return names.join('');
  }
  return `${names.slice(0, -1).join(', ')} and ${names[names.length - 1]}`;
}

/**
 * Everything this Mac still needs, one entry per fix rather than per app and platform, in the
 * order it's worth doing them: tools first, then GitHub, then each app's keys.
 */
export function todos(r: Readiness): Todo[] {
  const out: Todo[] = [];
  const { toolchain, tools } = r;
  if (!toolchain.xcode) {
    out.push({ detail: 'From the App Store; open it once so it finishes installing.', id: 'xcode', title: 'Install Xcode' });
  }
  const missingTools = [
    !tools.bun && 'bun',
    !tools.node && 'node',
    !tools.cocoapods && 'CocoaPods',
    !tools.gh && 'the GitHub CLI',
  ].filter((t): t is string => Boolean(t));
  if (missingTools.length) {
    out.push(
      tools.brew
        ? { action: { kind: 'install-tools' }, detail: `${listing(missingTools)}, with Homebrew.`, id: 'tools', title: 'Install build tools' }
        : { detail: 'Paste the install line from brew.sh into Terminal, then come back.', id: 'tools', title: 'Install Homebrew' },
    );
  }
  if (!toolchain.android_sdk) {
    out.push({ detail: 'Install Android Studio and run its setup, which downloads the SDK.', id: 'sdk', title: 'Install the Android SDK' });
  }
  if (!toolchain.simulator) {
    out.push({ detail: 'In Xcode: Settings, Components. Builds launch the app on it once.', id: 'sim', title: 'Add an iPhone simulator' });
  }
  if (!toolchain.emulator) {
    out.push({
      detail: 'In Android Studio: Device Manager, with an x86_64 image on an Intel Mac. Builds launch the app on it once.',
      id: 'emulator',
      title: 'Create an Android emulator',
    });
  }

  const github = r.github;
  if (github?.gh && !github.login) {
    const waiting = github.signing_in && 'Ok' in github.signing_in ? github.signing_in.Ok : null;
    const failed = github.signing_in && 'Err' in github.signing_in ? github.signing_in.Err : null;
    out.push(
      waiting
        ? {
            action: { kind: 'open-github', url: waiting.url },
            detail: `Enter ${waiting.code} at github.com/login/device and approve.`,
            id: 'github',
            title: 'Finish signing in to GitHub',
          }
        : {
            action: { kind: 'sign-in' },
            detail: failed ? `The last try didn't finish: ${failed}` : 'Then your apps on the queue set themselves up here, private ones too.',
            id: 'github',
            title: 'Sign in to GitHub',
          },
    );
  }

  const needKeys = r.apps
    .filter((a) => [...a.ios, ...a.android].some((i) => i.code === 'signing' || i.code === 'eas'))
    .map((a) => appName(a.key));
  if (needKeys.length) {
    out.push({
      detail: 'On your laptop: Launchbay, Build Macs, Send keys. They arrive encrypted for this Mac alone.',
      id: 'keys',
      title: `Send signing keys for ${listing(needKeys)}`,
    });
  }
  if (!r.uploads.ios || !r.uploads.android) {
    const stores = [!r.uploads.ios && 'App Store', !r.uploads.android && 'Google Play'].filter((s): s is string => Boolean(s));
    out.push({
      detail: 'They come with any app’s keys from your laptop, so this Mac can upload what it builds.',
      id: 'stores',
      title: `Send your ${listing(stores)} keys`,
    });
  }
  for (const a of r.apps) {
    const gone = [...a.ios, ...a.android].find((i) => i.code === 'folder');
    if (gone) {
      out.push({ action: { kind: 'clone', key: a.key }, detail: gone.text, id: `gone-${a.key}`, title: `Clone ${appName(a.key)} again` });
    }
  }
  for (const m of r.missing) {
    const name = appName(m.key);
    if (m.error) {
      out.push({ action: { kind: 'clone', key: m.key }, detail: m.error, id: `m-${m.key}`, title: `Set up ${name} again` });
    } else if (!m.auto) {
      out.push(
        m.path
          ? { action: { kind: 'adopt', key: m.key }, detail: `Found in ${m.path.replace(/^\/Users\/[^/]+/, '~')}.`, id: `m-${m.key}`, title: `Build ${name} here` }
          : { action: { kind: 'clone', key: m.key }, detail: 'It\u2019s on your queue but not yours on GitHub, so it\u2019s only set up here if you ask.', id: `m-${m.key}`, title: `Build ${name} here` },
      );
    }
  }
  return out;
}
