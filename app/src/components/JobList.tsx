import { Pressable, ScrollView, Text, View } from 'react-native';

import type { Job } from '../api';
import { describeJob, describeWhen, projectName } from '../format';
import { STATUS_TEXT } from '../status';
import { ProjectIcon } from './ProjectIcon';
import { StatusDot } from './StatusDot';

interface RowProps {
  job: Job;
  now: number;
  onSelect: (id: number) => void;
  selected: boolean;
  token: string | null;
}

function JobRow({ job, now, onSelect, selected, token }: RowProps) {
  return (
    <Pressable
      accessibilityLabel={`job ${job.id}`}
      accessibilityRole="button"
      className={`flex-row items-center gap-2.5 border-b border-stone-200 px-3.5 py-2.5 dark:border-stone-800 ${
        selected ? 'bg-blue-50 dark:bg-blue-950' : ''
      }`}
      onAccessibilityTap={() => onSelect(job.id)}
      onPress={() => onSelect(job.id)}
    >
      {token && <ProjectIcon key={job.cwd} project={job.cwd} token={token} />}
      <StatusDot status={job.status} />
      <View className="flex-1 gap-0.5">
        <Text className="text-[13px] font-medium text-stone-900 dark:text-stone-100" numberOfLines={1}>
          {describeJob(job)}
        </Text>
        <Text className="text-[11px] text-stone-500 dark:text-stone-400" numberOfLines={1}>
          #{job.id} · {projectName(job)} · {job.lane}
        </Text>
      </View>
      <Text className={`text-[11px] ${STATUS_TEXT[job.status]}`}>{describeWhen(job, now) || job.status}</Text>
    </Pressable>
  );
}

interface Props {
  jobs: Job[];
  now: number;
  onSelect: (id: number) => void;
  selectedId: number | null;
  token: string | null;
}

export function JobList({ jobs, now, onSelect, selectedId, token }: Props) {
  if (!jobs.length) {
    return (
      <View className="items-center p-6">
        <Text className="text-stone-500 dark:text-stone-400">No jobs yet. Queue a build to get started.</Text>
      </View>
    );
  }
  return (
    <ScrollView>
      {jobs.map((job) => (
        <JobRow job={job} key={job.id} now={now} onSelect={onSelect} selected={job.id === selectedId} token={token} />
      ))}
    </ScrollView>
  );
}
