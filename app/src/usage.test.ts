import { expect, mock, test } from 'bun:test';

await mock.module('@react-native-async-storage/async-storage', () => ({ default: {} }));
await mock.module('posthog-react-native', () => ({ PostHog: class {}, PostHogPersistedProperty: {} }));
const { clean } = await import('./usage');

const error = (value: string, filename = 'main.jsbundle.js') =>
  clean({
    event: '$exception',
    properties: { $exception_list: [{ type: 'Error', value, stacktrace: { frames: [{ filename, lineno: 7 }] } }], $exception_message: value },
  } as never);

test('messages that could name an app or a path are removed, the rest of the report stays', () => {
  for (const m of ['no eas.json in /Users/sam/secret-app', 'JSON Parse error: secret-app', "Cannot read property 'id' of undefined: secret-app"]) {
    const sent = JSON.stringify(error(m));
    expect(sent).not.toContain('secret-app');
    expect(sent).toContain('"lineno":7');
  }
  expect(JSON.stringify(error("Cannot read property 'id' of undefined"))).toContain("'id' of undefined");
});

test('the path to the app does not name the person', () => {
  const sent = JSON.stringify(error('', '/Users/sam/Applications/Launchbay.app/Contents/Resources/main.jsbundle.js'));
  expect(sent).toContain('~/Applications/Launchbay.app');
  expect(sent).not.toContain('sam');
});

test('links are removed, and each event says which app sent it', () => {
  const sent = clean({ event: 'Application Opened', properties: { from_background: false, url: 'launchbay://x' } } as never);
  expect(sent?.properties).toEqual({ app: expect.stringMatching(/^launchbay(-runner)?$/), from_background: false });
});

test('both apps have the same copy', async () => {
  for (const file of ['src/usage.ts', 'src/usage.test.ts', 'src/components/UsageSetting.tsx']) {
    const read = (app: string) => Bun.file(`${import.meta.dir}/../../${app}/${file}`).text();
    expect(await read('app')).toBe(await read('runner'));
  }
});
