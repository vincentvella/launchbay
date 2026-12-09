import { useState } from 'react';
import { Text, View } from 'react-native';

import { cancelJob, retryJob } from '../api';
import type { Job } from '../api';
import { describeJob, describeWhen, isSubmittable } from '../format';
import { STATUS_TEXT } from '../status';
import { useLog } from '../useLog';
import { Button } from './Button';
import { LogView } from './LogView';
import { canPromote } from '../promote';
import { PromoteForm } from './PromoteForm';
import { ProjectIcon } from './ProjectIcon';
import { StatusDot } from './StatusDot';
import { SubmitForm } from './SubmitForm';

interface Props {
  job: Job;
  now: number;
  onSelect: (id: number) => void;
  token: string;
}

function errorMessage(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

export function JobDetail({ job, now, onSelect, token }: Props) {
  const log = useLog(token, job.id);
  const [error, setError] = useState<string | null>(null);
  const [promoting, setPromoting] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const active = job.status === 'queued' || job.status === 'running';
  const when = describeWhen(job, now);

  async function act(action: () => Promise<Job>, select: boolean): Promise<void> {
    setError(null);
    try {
      const result = await action();
      if (select) {
        onSelect(result.id);
      }
    } catch (e) {
      setError(errorMessage(e));
    }
  }

  return (
    <View className="flex-1 gap-1.5 p-4">
      <View className="flex-row items-center gap-2.5">
        <ProjectIcon key={job.cwd} project={job.cwd} size={36} token={token} />
        <StatusDot status={job.status} />
        <Text className="text-base font-semibold text-stone-900 dark:text-stone-100">
          #{job.id} {describeJob(job)}
        </Text>
        <View className="ml-auto flex-row gap-2">
          {active && (
            <Button
              disabled={job.cancel_requested}
              label={job.cancel_requested ? 'Canceling…' : 'Cancel'}
              onPress={() => act(() => cancelJob(token, job.id), false)}
            />
          )}
          {!active && <Button label="Retry" onPress={() => act(() => retryJob(token, job.id), true)} />}
          {canPromote(job) && (
            <Button label={promoting ? 'Close' : 'Promote…'} onPress={() => setPromoting((p) => !p)} />
          )}
          {isSubmittable(job) && (
            <Button
              label={submitting ? 'Close' : 'Submit to store…'}
              onPress={() => setSubmitting((s) => !s)}
              primary={!submitting}
            />
          )}
        </View>
      </View>
      <Text className={`text-xs ${STATUS_TEXT[job.status]}`}>
        {job.status}
        {when ? ` · ${when}` : ''}
        {job.error ? ` · ${job.error}` : ''}
      </Text>
      <Text className="font-mono text-[11px] text-stone-500 dark:text-stone-400" numberOfLines={1} selectable>
        {job.cwd}
      </Text>
      {job.artifact && (
        <Text className="font-mono text-[11px] text-stone-900 dark:text-stone-100" numberOfLines={1} selectable>
          → {job.artifact}
        </Text>
      )}
      {job.fingerprint && (
        <Text className="font-mono text-[11px] text-stone-500 dark:text-stone-400" numberOfLines={1} selectable>
          native fingerprint {job.fingerprint}
          {job.runtime_version && job.runtime_version !== job.fingerprint ? ` · runtime ${job.runtime_version}` : ''}
        </Text>
      )}
      {error && <Text className="text-orange-700 dark:text-orange-400">{error}</Text>}
      {submitting && isSubmittable(job) && (
        <SubmitForm
          job={job}
          onQueued={(queued) => {
            setSubmitting(false);
            onSelect(queued.id);
          }}
          token={token}
        />
      )}
      {promoting && canPromote(job) && (
        <PromoteForm
          job={job}
          onQueued={(queued) => {
            setPromoting(false);
            onSelect(queued.id);
          }}
          token={token}
        />
      )}
      <LogView log={log} />
    </View>
  );
}
