import type { ReactNode } from 'react';
import { Text, View } from 'react-native';

interface Props {
  children: ReactNode;
  title: string;
}

/** A titled block of the main view. */
export function Section({ children, title }: Props) {
  return (
    <View className="gap-2 border-t border-stone-200 px-4 py-3 dark:border-stone-800">
      <Text className="text-[11px] font-semibold uppercase tracking-wide text-stone-500 dark:text-stone-400">{title}</Text>
      {children}
    </View>
  );
}
