import { Text, View } from 'react-native';

import type { SharedJob } from '../api';
import { describeJob, duration } from '../format';
import { Section } from './Section';

interface Props {
  jobs: SharedJob[];
  title: string;
}

const STATUS: Record<string, { color: string; word: string }> = {
  canceled: { color: 'text-stone-500', word: 'Canceled' },
  failed: { color: 'text-red-700 dark:text-red-400', word: 'Failed' },
  queued: { color: 'text-stone-500', word: 'Waiting' },
  running: { color: 'text-blue-700 dark:text-blue-400', word: 'Building' },
  succeeded: { color: 'text-green-700 dark:text-green-400', word: 'Done' },
};

/** Shared jobs, one line each: what, how it ended, how long it took. Nothing when there are none. */
export function JobRows({ jobs, title }: Props) {
  if (!jobs.length) {
    return null;
  }
  return (
    <Section title={title}>
      {jobs.map((j) => {
        const s = STATUS[j.status] ?? { color: 'text-stone-500', word: j.status };
        const took = j.started && j.finished ? duration((j.finished - j.started) / 1000) : '';
        return (
          <View className="flex-row items-baseline gap-3" key={j.id}>
            <Text className="flex-1 text-[13px] text-stone-900 dark:text-stone-100" numberOfLines={1}>
              {describeJob(j)}
              {j.pin ? `, on ${j.pin}` : ''}
            </Text>
            <Text className="text-[12px] tabular-nums text-stone-500 dark:text-stone-400">{took}</Text>
            <Text className={`w-[64px] text-right text-[12px] font-medium ${s.color}`}>{s.word}</Text>
          </View>
        );
      })}
    </Section>
  );
}
