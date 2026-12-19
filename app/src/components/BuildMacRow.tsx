import { useState } from 'react';
import { Text, View } from 'react-native';

import type { BuildMac } from '../api';
import { sendKeys, updateBuildMac } from '../api';
import { AppPicker } from './AppPicker';
import { Button } from './Button';

interface Props {
  apps: { name: string; project: string }[];
  mac: BuildMac;
  token: string;
}

/** One build Mac on the queue: whether it's there, and sending it apps' keys. */
export function BuildMacRow({ apps, mac, token }: Props) {
  const [open, setOpen] = useState(false);
  const [picked, setPicked] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<{ error: boolean; text: string } | null>(null);

  async function update(): Promise<void> {
    setBusy(true);
    setResult(null);
    try {
      await updateBuildMac(token, mac.name);
      setResult({ error: false, text: `Asked ${mac.name} to update: it checks within five minutes, and installs a newer Launchbay between builds.` });
    } catch (e) {
      setResult({ error: true, text: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  }

  async function send(): Promise<void> {
    setBusy(true);
    setResult(null);
    try {
      const { sent } = await sendKeys(token, mac.name, picked);
      setResult({ error: false, text: `Sent keys for ${sent.length} app${sent.length === 1 ? '' : 's'}, encrypted for ${mac.name} alone. It puts them in place within a minute.` });
      setPicked([]);
      setOpen(false);
    } catch (e) {
      setResult({ error: true, text: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  }

  return (
    <View className="gap-2 py-2">
      <View className="flex-row items-center gap-3">
        <View className={`h-2 w-2 rounded-full ${mac.online ? 'bg-green-600' : 'bg-stone-400'}`} />
        <View className="flex-1">
          <Text className="text-[14px] text-stone-900 dark:text-stone-100">{mac.name}</Text>
          <Text className="text-[12px] text-stone-500">
            {mac.online ? 'Online' : 'Offline'}
            {mac.version ? `, Launchbay ${mac.version}` : ''}
          </Text>
        </View>
        <Button disabled={busy} label="Update" onPress={update} />
        {mac.can_receive ? (
          <Button label={open ? 'Cancel' : 'Send keys'} onPress={() => setOpen((o) => !o)} />
        ) : (
          <Text className="max-w-[260px] text-right text-[12px] text-stone-500">Joined before 0.3.2: remove it and join again to send it keys.</Text>
        )}
      </View>
      {open && (
        <View className="ml-5 gap-2">
          <Text className="text-[12px] text-stone-500">Signing keys, secrets and store keys for:</Text>
          <AppPicker apps={apps} onChange={setPicked} picked={picked} />
          <View className="flex-row">
            <Button disabled={busy || !picked.length} label={busy ? 'Sending…' : picked.length ? `Send ${picked.length}` : 'Send'} onPress={send} primary />
          </View>
        </View>
      )}
      {result && <Text className={`ml-5 text-[12px] ${result.error ? 'text-red-700 dark:text-red-400' : 'text-green-700 dark:text-green-400'}`}>{result.text}</Text>}
    </View>
  );
}
