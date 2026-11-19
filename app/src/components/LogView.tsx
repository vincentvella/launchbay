import { useRef } from 'react';
import { ScrollView, Text } from 'react-native';
import type { ScrollViewInstance } from 'react-native';

import type { LogState } from '../useLog';

export function LogView({ log }: { log: LogState }) {
  const scroll = useRef<ScrollViewInstance>(null);
  return (
    <ScrollView
      className="flex-1 rounded-md border border-stone-200 bg-white p-2.5 dark:border-stone-800 dark:bg-stone-900"
      onContentSizeChange={() => scroll.current?.scrollToEnd({ animated: false })}
      ref={scroll}
    >
      {log.trimmed && (
        <Text className="font-mono text-[11px] text-stone-500 dark:text-stone-400">… earlier output trimmed …</Text>
      )}
      <Text className="font-mono text-[11px] leading-[15px] text-stone-900 dark:text-stone-100" selectable>
        {log.text || ' '}
      </Text>
    </ScrollView>
  );
}
