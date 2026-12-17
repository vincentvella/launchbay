import { useEffect, useState } from 'react';
import { Text, View } from 'react-native';

import type { LocalJob } from '../api';
import { jobLog } from '../api';
import { duration, tail } from '../format';
import { Section } from './Section';

interface Props {
  building: { job: LocalJob; remote: number }[];
  now: number;
  /** Shared jobs waiting that this Mac can take. */
  waiting: number;
  token: string;
}

const LOG_MS = 2000;

/** A build this Mac is running, with the last lines of its log. */
function Build({ job, now, token }: { job: LocalJob; now: number; token: string }) {
  const [log, setLog] = useState('');

  useEffect(() => {
    let live = true;
    async function load(): Promise<void> {
      const text = await jobLog(token, job.id).catch(() => '');
      if (live) {
        setLog(text);
      }
    }
    load();
    const timer = setInterval(load, LOG_MS);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, [job.id, token]);

  const platform = job.cmd.includes('ios') ? 'iOS' : 'Android';
  const app = job.cwd.split('/').filter(Boolean).pop() ?? 'app';
  return (
    <View className="gap-2">
      <View className="flex-row items-baseline">
        <Text className="flex-1 text-[15px] text-blue-700 dark:text-blue-400">
          Building {app} for {platform}
        </Text>
        <Text className="text-[13px] tabular-nums text-stone-500 dark:text-stone-400">
          {job.started_at ? duration(now - job.started_at) : 'starting'}
        </Text>
      </View>
      <Text className="rounded-md bg-stone-100 px-3 py-2 font-mono text-[11px] leading-[16px] text-stone-700 dark:bg-stone-900 dark:text-stone-300" selectable>
        {tail(log, 6) || '…'}
      </Text>
    </View>
  );
}

/** What this Mac is doing: its builds, or that it's idle and how much is waiting for it. */
export function BuildingNow({ building, now, token, waiting }: Props) {
  return (
    <Section title="Now">
      {building.length ? (
        building.map((b) => <Build job={b.job} key={b.job.id} now={now} token={token} />)
      ) : (
        <Text className="text-[13px] text-stone-500 dark:text-stone-400">
          {waiting ? `Idle, with ${waiting} build${waiting > 1 ? 's' : ''} waiting it can take.` : 'Idle. Nothing on the queue for this Mac.'}
        </Text>
      )}
    </Section>
  );
}
