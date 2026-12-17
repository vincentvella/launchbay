import type { ReactNode } from 'react';
import { Text, View } from 'react-native';

interface Props {
  children: ReactNode;
  /** Shown at the heading's right, lined up with the content's columns. */
  right?: ReactNode;
  title: string;
}

/** A part of the main view under a plain heading. */
export function Section({ children, right, title }: Props) {
  return (
    <View className="gap-2 px-5 pb-4 pt-3">
      <View className="flex-row items-baseline">
        <Text className="flex-1 text-[13px] font-semibold text-stone-900 dark:text-stone-100">{title}</Text>
        {right}
      </View>
      {children}
    </View>
  );
}
