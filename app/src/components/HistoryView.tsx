import { useMemo } from 'react';
import { Pressable, ScrollView, Text, View } from 'react-native';

import type { Job } from '../api';
import { duration } from '../format';
import type { BuildStats } from '../stats';
import { buildStats, ccacheHitRate, RECENT } from '../stats';
import { STATUS_DOT } from '../status';
import { ProjectIcon } from './ProjectIcon';

const BAR_HEIGHT = 40;

interface Props {
  jobs: Job[];
  onSelect: (id: number) => void;
  token: string;
}

interface RowProps {
  onSelect: (id: number) => void;
  stats: BuildStats;
  token: string;
}

function runSeconds(job: Job): number {
  return (job.finished_at ?? 0) - (job.started_at ?? 0);
}

function barLabel(job: Job): string {
  const rate = ccacheHitRate(job);
  const ccache = rate === null ? '' : `, ccache ${Math.round(rate * 100)}% hits`;
  return `job ${job.id} ${job.status} in ${duration(runSeconds(job))}${ccache}`;
}

function Bars({ onSelect, runs }: { onSelect: (id: number) => void; runs: Job[] }) {
  const longest = Math.max(1, ...runs.map(runSeconds));
  return (
    <View className="flex-row items-end gap-[3px]" style={{ height: BAR_HEIGHT }}>
      {runs.map((job) => (
        <Pressable
          accessibilityLabel={barLabel(job)}
          accessibilityRole="button"
          key={job.id}
          onAccessibilityTap={() => onSelect(job.id)}
          onPress={() => onSelect(job.id)}
        >
          <View
            className={`w-2 rounded-sm ${STATUS_DOT[job.status]}`}
            style={{ height: Math.max(3, Math.round((runSeconds(job) / longest) * BAR_HEIGHT)) }}
          />
        </Pressable>
      ))}
    </View>
  );
}

function Row({ onSelect, stats, token }: RowProps) {
  const total = stats.succeeded + stats.failed;
  const timing = [
    stats.medianSeconds !== null && `median ${duration(stats.medianSeconds)}`,
    stats.lastSeconds !== null && `last ${duration(stats.lastSeconds)}`,
    stats.ccacheHitRate !== null && `ccache ${Math.round(stats.ccacheHitRate * 100)}% hits`,
  ].filter(Boolean);
  return (
    <View className="flex-row items-center gap-3 border-b border-stone-200 px-4 py-3 dark:border-stone-800">
      <ProjectIcon project={stats.key.split('\n')[0]} size={32} token={token} />
      <View className="flex-1 gap-0.5">
        <Text className="font-semibold text-stone-900 dark:text-stone-100">{stats.project}</Text>
        <Text className="text-stone-600 dark:text-stone-300">{stats.label}</Text>
        <Text className="text-xs text-stone-500 dark:text-stone-400">
          {[`${stats.succeeded} of ${total} succeeded`, ...timing].join(' · ')}
        </Text>
      </View>
      <Bars onSelect={onSelect} runs={stats.runs} />
    </View>
  );
}

/** How each kind of build has gone lately: success rate, typical duration, and its last runs as bars. */
export function HistoryView({ jobs, onSelect, token }: Props) {
  const stats = useMemo(() => buildStats(jobs), [jobs]);
  if (!stats.length) {
    return (
      <View className="flex-1 items-center justify-center">
        <Text className="text-stone-500 dark:text-stone-400">No finished builds yet.</Text>
      </View>
    );
  }
  return (
    <ScrollView className="flex-1">
      <Text className="px-4 pb-1 pt-3 text-xs text-stone-500 dark:text-stone-400">
        The last {RECENT} finished builds of each kind; timing and ccache count successful runs only. Click a bar to open its job.
      </Text>
      {stats.map((s) => (
        <Row key={s.key} onSelect={onSelect} stats={s} token={token} />
      ))}
    </ScrollView>
  );
}
