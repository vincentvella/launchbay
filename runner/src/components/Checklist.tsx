import { useState } from 'react';
import { Text, View } from 'react-native';

import type { Readiness } from '../api';
import { adoptApp, cloneApp, installTools } from '../api';
import { appName } from '../format';
import { Button } from './Button';
import { CheckRow } from './CheckRow';
import { GitHubRow } from './GitHubRow';
import { Section } from './Section';

interface Props {
  onChanged: () => void;
  readiness: Readiness | null;
  token: string;
}

function missingDetail(m: Readiness['missing'][number]): string {
  if (m.error) {
    return `Couldn't set it up: ${m.error}`;
  }
  if (m.auto) {
    return 'Yours on GitHub: setting it up here by itself';
  }
  return m.path
    ? `On your queue; found in ${m.path.replace(/^\/Users\/[^/]+/, '~')}`
    : 'On your queue, not on this Mac. Apps whose keys your laptop sends arrive by themselves';
}

/** What this Mac has and lacks to build each app, with a button where Launchbay can do it. */
export function Checklist({ onChanged, readiness, token }: Props) {
  const [cloning, setCloning] = useState<string | null>(null);
  const [installing, setInstalling] = useState(false);
  const [error, setError] = useState<string | null>(null);

  if (!readiness) {
    return (
      <Section title="This Mac">
        <Text className="text-stone-500 dark:text-stone-400">Checking…</Text>
      </Section>
    );
  }

  async function take(key: string, found: boolean): Promise<void> {
    setCloning(key);
    setError(null);
    try {
      await (found ? adoptApp(token, key) : cloneApp(token, key));
      onChanged();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setCloning(null);
    }
  }

  async function install(): Promise<void> {
    setInstalling(true);
    setError(null);
    try {
      await installTools(token);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setInstalling(false);
    }
  }

  const { toolchain, tools, uploads } = readiness;
  const missingTools = [
    tools.bun ? null : 'bun',
    tools.node ? null : 'node',
    tools.cocoapods ? null : 'CocoaPods',
    tools.gh ? null : 'the GitHub CLI',
  ].filter(Boolean);
  const toolsDetail = !missingTools.length
    ? undefined
    : tools.brew
      ? `Missing ${missingTools.join(', ')}; Launchbay installs them with Homebrew`
      : 'Install Homebrew first: paste the line from brew.sh in Terminal, then come back';
  return (
    <Section title="This Mac">
      <CheckRow detail={toolchain.xcode ? undefined : 'Install Xcode from the App Store, then open it once'} label="Xcode" ok={toolchain.xcode} />
      <CheckRow
        action={
          missingTools.length && tools.brew ? (
            <Button disabled={installing} label={installing ? 'Installing…' : 'Install'} onPress={install} />
          ) : undefined
        }
        detail={installing && missingTools.length ? 'Installing; this takes a few minutes' : toolsDetail}
        label="Build tools (bun, node, CocoaPods, GitHub CLI)"
        ok={!missingTools.length}
      />
      {readiness.github && <GitHubRow github={readiness.github} onError={setError} token={token} />}
      <CheckRow
        detail={toolchain.android_sdk ? undefined : 'Install Android Studio and run its setup, which downloads the SDK'}
        label="Android SDK"
        ok={toolchain.android_sdk}
      />
      <CheckRow
        detail={toolchain.emulator ? undefined : 'Create an emulator in Android Studio (an x86_64 image on an Intel Mac), for the launch test'}
        label="Android emulator"
        ok={toolchain.emulator}
      />
      <CheckRow detail={toolchain.simulator ? undefined : 'Add an iPhone simulator in Xcode, for the launch test'} label="iPhone simulator" ok={toolchain.simulator} />
      <CheckRow
        detail={uploads.ios && uploads.android ? undefined : 'They come with the app file from your laptop (below)'}
        label={`Store uploads: ${[uploads.ios && 'App Store', uploads.android && 'Google Play'].filter(Boolean).join(', ') || 'none yet'}`}
        ok={uploads.ios && uploads.android}
      />
      {readiness.missing.map((m) => (
        <CheckRow
          action={
            m.auto && !m.error ? undefined : (
              <Button
                disabled={cloning !== null}
                label={cloning === m.key ? '…' : m.path ? 'Build it here' : 'Clone'}
                onPress={() => take(m.key, Boolean(m.path))}
              />
            )
          }
          detail={missingDetail(m)}
          key={m.key}
          label={appName(m.key)}
          ok={false}
        />
      ))}
      {readiness.apps.map((a) => (
        <View className="gap-1" key={a.key}>
          <CheckRow detail={a.ios.join('; ') || undefined} label={`${appName(a.key)} on iOS`} ok={!a.ios.length} />
          <CheckRow detail={a.android.join('; ') || undefined} label={`${appName(a.key)} on Android`} ok={!a.android.length} />
        </View>
      ))}
      {error && <Text className="text-red-700 dark:text-red-400">{error}</Text>}
    </Section>
  );
}
