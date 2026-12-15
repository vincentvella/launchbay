import { useState } from 'react';
import { Text, View } from 'react-native';

import type { Readiness } from '../api';
import { cloneApp } from '../api';
import { appName } from '../format';
import { Button } from './Button';
import { CheckRow } from './CheckRow';
import { Section } from './Section';

interface Props {
  onChanged: () => void;
  readiness: Readiness | null;
  token: string;
}

/** What this Mac has and lacks to build each app, with a button where Launchbay can do it. */
export function Checklist({ onChanged, readiness, token }: Props) {
  const [cloning, setCloning] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  if (!readiness) {
    return (
      <Section title="This Mac">
        <Text className="text-stone-500 dark:text-stone-400">Checking…</Text>
      </Section>
    );
  }

  async function clone(key: string): Promise<void> {
    setCloning(key);
    setError(null);
    try {
      await cloneApp(token, key);
      onChanged();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setCloning(null);
    }
  }

  const { toolchain, uploads } = readiness;
  return (
    <Section title="This Mac">
      <CheckRow detail={toolchain.xcode ? undefined : 'Install Xcode from the App Store, then open it once'} label="Xcode" ok={toolchain.xcode} />
      <CheckRow
        detail={toolchain.android_sdk ? undefined : 'Install Android Studio and its SDK; set ANDROID_HOME in your shell, then set up Launchbay again'}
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
          action={<Button disabled={cloning !== null} label={cloning === m.key ? 'Cloning…' : 'Clone'} onPress={() => clone(m.key)} />}
          detail="Not on this Mac yet"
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
