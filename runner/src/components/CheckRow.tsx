import type { ReactNode } from 'react';
import { Text, View } from 'react-native';

interface Props {
  action?: ReactNode;
  detail?: string;
  label: string;
  ok: boolean;
}

/** One line of the checklist: done, or what's missing and what to do about it. */
export function CheckRow({ action, detail, label, ok }: Props) {
  return (
    <View className="flex-row items-start gap-2">
      <Text className={ok ? 'text-green-700 dark:text-green-400' : 'text-orange-600 dark:text-orange-400'}>{ok ? '✓' : '•'}</Text>
      <View className="flex-1">
        <Text className="text-[13px] text-stone-900 dark:text-stone-100">{label}</Text>
        {detail && <Text className="text-[12px] text-stone-500 dark:text-stone-400">{detail}</Text>}
      </View>
      {action}
    </View>
  );
}
