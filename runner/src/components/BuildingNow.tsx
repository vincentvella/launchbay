import { useEffect, useState } from 'react';
import { Text, View } from 'react-native';

import type { LocalJob } from '../api';
import { jobLog } from '../api';
import { duration, tail } from '../format';
import { Section } from './Section';

interface Props {
  building: { job: LocalJob; remote: number }[];
  now: number;
  token: string;
}

const LOG_MS = 2000;

/** The build this Mac is running, with the last lines of its log. */
function Build({ job, now, remote, token }: { job: LocalJob; now: number; remote: number; token: string }) {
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
    <View className="gap-1">
      <Text className="text-[13px] font-medium text-stone-900 dark:text-stone-100">
        {app} · {platform} · shared job {remote}
        {job.started_at ? ` · ${duration(now - job.started_at)}` : ' · waiting for a lane'}
      </Text>
      <Text className="rounded-md bg-stone-100 p-2 font-mono text-[11px] text-stone-700 dark:bg-stone-900 dark:text-stone-300" selectable>
        {tail(log, 10) || '…'}
      </Text>
    </View>
  );
}

export function BuildingNow({ building, now, token }: Props) {
  return (
    <Section title="Building now">
      {building.length ? (
        building.map((b) => <Build job={b.job} key={b.job.id} now={now} remote={b.remote} token={token} />)
      ) : (
        <Text className="text-stone-500 dark:text-stone-400">Nothing right now.</Text>
      )}
    </Section>
  );
}
