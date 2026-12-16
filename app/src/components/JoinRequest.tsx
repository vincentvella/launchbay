import { useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import type { PendingJoin } from '../api';
import { Button } from './Button';

interface Props {
  apps: { name: string; project: string }[];
  join: PendingJoin;
  onApprove: (send: string[]) => Promise<void>;
  onDismiss: () => void;
}

/**
 * One Mac asking to join: its code to check against the one on its screen, the apps whose keys
 * to send it (none ticked until the person ticks them), and Approve.
 */
export function JoinRequest({ apps, join, onApprove, onDismiss }: Props) {
  const [send, setSend] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const runner = join.kind === 'runner';

  function toggle(project: string): void {
    setSend((s) => (s.includes(project) ? s.filter((p) => p !== project) : [...s, project]));
  }

  async function approve(): Promise<void> {
    setBusy(true);
    try {
      await onApprove(send);
    } finally {
      setBusy(false);
    }
  }

  return (
    <View
      accessibilityRole="alert"
      className="mx-4 mt-2 gap-2 rounded-md border border-orange-300 bg-orange-50 px-3 py-2 dark:border-orange-900 dark:bg-orange-950"
    >
      <View className="flex-row items-center gap-3">
        <Text className="flex-1 text-[13px] text-orange-900 dark:text-orange-200">
          {join.name} wants to join your build queue{runner ? ' and take builds' : ' to queue and watch builds'}. Approve it
          only if it shows <Text className="font-mono font-semibold">{join.code}</Text>.
        </Text>
        <Button disabled={busy} label={busy ? 'Approving…' : send.length ? `Approve and send ${send.length}` : 'Approve'} onPress={approve} primary />
        <Pressable accessibilityLabel="Dismiss" accessibilityRole="button" hitSlop={8} onAccessibilityTap={onDismiss} onPress={onDismiss}>
          <Text className="text-[15px] text-orange-900 dark:text-orange-200">✕</Text>
        </Pressable>
      </View>
      {runner && apps.length > 0 && (
        <View className="flex-row flex-wrap items-center gap-x-4 gap-y-1">
          <Text className="text-[12px] text-orange-900 dark:text-orange-200">
            Send signing keys, secrets and store keys for:
          </Text>
          {apps.map((a) => {
            const on = send.includes(a.project);
            return (
              <Pressable
                accessibilityLabel={`Send ${a.name}'s keys`}
                accessibilityRole="checkbox"
                accessibilityState={{ checked: on }}
                key={a.project}
                onAccessibilityTap={() => toggle(a.project)}
                onPress={() => toggle(a.project)}
              >
                <Text className="text-[13px] text-orange-950 dark:text-orange-100">
                  {on ? '☑' : '☐'} {a.name}
                </Text>
              </Pressable>
            );
          })}
        </View>
      )}
    </View>
  );
}
