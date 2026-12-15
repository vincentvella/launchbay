import { useEffect, useState } from 'react';
import { Text, TextInput, View } from 'react-native';

import { hostName, join } from '../api';
import { Button } from './Button';

interface Props {
  failed: string | null;
  onStarted: () => void;
  token: string;
}

const input =
  'rounded-md border border-stone-300 bg-white px-2 py-1.5 text-[13px] text-stone-900 dark:border-stone-700 dark:bg-stone-900 dark:text-stone-100';

/** Puts this Mac on a build queue: its address, and a name for this Mac. */
export function JoinView({ failed, onStarted, token }: Props) {
  const [url, setUrl] = useState('');
  const [name, setName] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(failed);

  useEffect(() => {
    hostName().then((n) => setName((current) => current || n), () => undefined);
  }, []);

  async function start(): Promise<void> {
    setBusy(true);
    setError(null);
    try {
      await join(token, url.trim(), name.trim());
      onStarted();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <View className="flex-1 justify-center gap-3 px-8">
      <Text className="text-[17px] font-semibold text-stone-900 dark:text-stone-100">Join your build queue</Text>
      <Text className="text-stone-500 dark:text-stone-400">
        On your laptop, Launchbay shows it under Build Macs.
      </Text>
      <Text className="text-[12px] text-stone-600 dark:text-stone-300">Queue address</Text>
      <TextInput
        accessibilityLabel="Queue address"
        autoCapitalize="none"
        autoCorrect={false}
        className={input}
        onChangeText={setUrl}
        placeholder="https://launchbay-queue….workers.dev"
        value={url}
      />
      <Text className="text-[12px] text-stone-600 dark:text-stone-300">This Mac&apos;s name</Text>
      <TextInput
        accessibilityLabel="This Mac's name"
        autoCapitalize="none"
        autoCorrect={false}
        className={input}
        onChangeText={setName}
        value={name}
      />
      <View className="flex-row">
        <Button disabled={busy || !url.trim() || !name.trim()} label={busy ? 'Asking…' : 'Join'} onPress={start} primary />
      </View>
      {error && <Text className="text-red-700 dark:text-red-400">{error}</Text>}
    </View>
  );
}
