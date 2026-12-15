import { resourcePath } from 'basalt-core';
import { useEffect, useState } from 'react';
import { Text, View } from 'react-native';

import { bundledCli, installService } from '../api';
import { Button } from './Button';

/** The first screen on a fresh Mac: Launchbay's background service, which takes the builds. */
export function SetUpDaemon() {
  const [cli, setCli] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    bundledCli(resourcePath()).then(setCli, () => setCli(null));
  }, []);

  async function install(path: string): Promise<void> {
    setBusy(true);
    setError(null);
    try {
      const result = await installService(path);
      if (result.code !== 0) {
        setError((result.stderr || result.stdout).trim() || `exited with ${result.code}`);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <View className="flex-1 items-center justify-center gap-3 px-8">
      <Text className="text-[17px] font-semibold text-stone-900 dark:text-stone-100">Set up this Mac to take builds</Text>
      <Text className="text-center text-stone-500 dark:text-stone-400">
        Launchbay runs in the background, starts at login, and takes builds from your queue. It uses the tools your
        login shell sees: Xcode, the Android SDK, Java.
      </Text>
      {cli ? (
        <Button disabled={busy} label={busy ? 'Setting up…' : 'Set up'} onPress={() => install(cli)} primary />
      ) : (
        <Text className="text-center text-stone-500 dark:text-stone-400">
          This copy of Launchbay Runner doesn&apos;t carry the launchbay tool; build it with `bun run package`.
        </Text>
      )}
      {error && <Text className="text-center text-red-700 dark:text-red-400">{error}</Text>}
    </View>
  );
}
