import { useEffect, useState } from 'react';
import { ScrollView, Text, View } from 'react-native';

import type { BuildMac, Exported } from '../api';
import { exportApp, listBuildMacs, listSendable, queueLink } from '../api';
import { BuildMacRow } from './BuildMacRow';
import { Button } from './Button';

interface Props {
  token: string;
}

/** What a build Mac's Launchbay Runner needs from this Mac: the queue's address and each app's keys. */
export function BuildMacsView({ token }: Props) {
  const [queue, setQueue] = useState<{ name: string; url: string } | null | undefined>(undefined);
  const [busy, setBusy] = useState<string | null>(null);
  const [exported, setExported] = useState<{ project: string; result: Exported } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [macs, setMacs] = useState<BuildMac[] | null>(null);
  const [sendable, setSendable] = useState<{ name: string; project: string }[]>([]);

  useEffect(() => {
    queueLink(token).then(setQueue, () => setQueue(null));
    listBuildMacs(token).then(setMacs, () => setMacs([]));
    listSendable(token).then(setSendable, () => setSendable([]));
  }, [token]);

  async function run(project: string): Promise<void> {
    setBusy(project);
    setError(null);
    setExported(null);
    try {
      setExported({ project, result: await exportApp(token, project) });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  }

  return (
    <ScrollView className="flex-1" contentContainerClassName="gap-4 p-6">
      {macs && macs.length > 0 && (
        <View className="max-w-[640px] gap-1">
          <Text className="text-[15px] font-semibold text-stone-900 dark:text-stone-100">Your build Macs</Text>
          {macs.map((m) => (
            <BuildMacRow apps={sendable} key={m.name} mac={m} token={token} />
          ))}
        </View>
      )}
      <Text className="text-[15px] font-semibold text-stone-900 dark:text-stone-100">Set up a build Mac</Text>
      <Text className="max-w-[640px] text-stone-600 dark:text-stone-400">
        On the build Mac, open Launchbay Runner. It asks for the queue&apos;s address, then shows a code; approve it
        in the card that appears here, ticking the apps whose keys it should get. To send keys later, use Send keys
        above. Exporting to a file, below, is for a Mac that isn&apos;t on your queue.
      </Text>
      <View className="gap-1">
        <Text className="text-[11px] font-semibold uppercase tracking-wide text-stone-500">Queue address</Text>
        {queue === undefined ? (
          <Text className="text-stone-500">…</Text>
        ) : queue ? (
          <Text className="font-mono text-[13px] text-stone-900 dark:text-stone-100" selectable>
            {queue.url}
          </Text>
        ) : (
          <Text className="text-stone-500">This Mac isn&apos;t on a build queue.</Text>
        )}
      </View>
      <View className="gap-2">
        <Text className="text-[11px] font-semibold uppercase tracking-wide text-stone-500">Signing keys and secrets</Text>
        {/* The same apps Send keys offers: one per app, named after its repo, and only those with a
            git remote -- an export carries the app's key, which is its remote. */}
        {sendable.map((a) => (
          <View className="flex-row items-center gap-3" key={a.project}>
            <Text className="flex-1 text-[13px] text-stone-900 dark:text-stone-100" numberOfLines={1}>
              {a.name}
              <Text className="text-stone-500"> {a.project.replace(/^\/Users\/[^/]+/, '~')}</Text>
            </Text>
            <Button disabled={busy !== null} label={busy === a.project ? 'Exporting…' : 'Export'} onPress={() => run(a.project)} />
          </View>
        ))}
        {!sendable.length && (
          <Text className="text-stone-500">No apps yet: build an app with a GitHub remote here first.</Text>
        )}
      </View>
      {exported && (
        <View className="gap-1 rounded-md border border-green-300 bg-green-50 p-3 dark:border-green-900 dark:bg-green-950">
          <Text className="text-[13px] text-green-900 dark:text-green-200">
            Wrote {exported.result.path.split('/').pop()} to your Desktop: {exported.result.files} files,{' '}
            {exported.result.secrets} secrets{exported.result.store ? ', store keys' : ''}. The passphrase, shown once:
          </Text>
          <Text className="font-mono text-[17px] font-semibold tracking-widest text-green-950 dark:text-green-100" selectable>
            {exported.result.passphrase}
          </Text>
        </View>
      )}
      {error && <Text className="text-red-700 dark:text-red-400">{error}</Text>}
    </ScrollView>
  );
}
