import { Text, View } from 'react-native';

import type { SharedJob } from '../api';
import { describeJob, duration } from '../format';
import { Section } from './Section';

interface Props {
  empty: string;
  jobs: SharedJob[];
  title: string;
}

const STATUS_COLOR: Record<string, string> = {
  canceled: 'text-stone-500',
  failed: 'text-red-700 dark:text-red-400',
  queued: 'text-stone-500',
  running: 'text-blue-700 dark:text-blue-400',
  succeeded: 'text-green-700 dark:text-green-400',
};

/** Shared jobs, one line each: what, how it ended, how long it took. */
export function JobRows({ empty, jobs, title }: Props) {
  return (
    <Section title={title}>
      {jobs.length ? (
        jobs.map((j) => (
          <View className="flex-row gap-2" key={j.id}>
            <Text className="flex-1 text-[13px] text-stone-900 dark:text-stone-100" numberOfLines={1}>
              {describeJob(j)}
              {j.pin ? ` · for ${j.pin}` : ''}
            </Text>
            <Text className={`text-[12px] ${STATUS_COLOR[j.status] ?? 'text-stone-500'}`}>
              {j.status}
              {j.started && j.finished ? ` · ${duration((j.finished - j.started) / 1000)}` : ''}
            </Text>
          </View>
        ))
      ) : (
        <Text className="text-stone-500 dark:text-stone-400">{empty}</Text>
      )}
    </Section>
  );
}
