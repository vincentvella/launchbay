import { DropTarget } from 'basalt-core';
import { useCallback, useEffect, useState } from 'react';
import { ScrollView, Text, View } from 'react-native';

import type { QueueView, Readiness, RunnerStatus } from '../api';
import { queueView, readiness as loadReadiness, setPaused } from '../api';
import { updateText } from '../format';
import { BuildingNow } from './BuildingNow';
import { Button } from './Button';
import { Checklist } from './Checklist';
import { ImportPanel } from './ImportPanel';
import { JobRows } from './JobRows';

interface Props {
  now: number;
  onChanged: () => void;
  status: RunnerStatus;
  token: string;
}

const QUEUE_MS = 5000;
const READINESS_MS = 30000;

/** This Mac on the queue: whether it takes builds, what it's building, what's next, what it lacks. */
export function Dashboard({ now, onChanged, status, token }: Props) {
  const [queue, setQueue] = useState<QueueView | null>(null);
  const [queueError, setQueueError] = useState<string | null>(null);
  const [ready, setReady] = useState<Readiness | null>(null);
  const [dropped, setDropped] = useState<string | null>(null);
  const [check, setCheck] = useState(0);

  const recheck = useCallback(() => {
    setCheck((c) => c + 1);
    onChanged();
  }, [onChanged]);

  useEffect(() => {
    let live = true;
    async function load(): Promise<void> {
      try {
        const q = await queueView(token);
        if (live) {
          setQueue(q);
          setQueueError(null);
        }
      } catch (e) {
        if (live) {
          setQueueError(e instanceof Error ? e.message : String(e));
        }
      }
    }
    load();
    const timer = setInterval(load, QUEUE_MS);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, [token]);

  useEffect(() => {
    let live = true;
    async function load(): Promise<void> {
      const r = await loadReadiness(token).catch(() => null);
      if (live && r) {
        setReady(r);
      }
    }
    load();
    const timer = setInterval(load, READINESS_MS);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, [token, check]);

  const host = status.queue?.url.replace(/^https?:\/\//, '') ?? '';
  return (
    <DropTarget
      accepts={['files']}
      // A plain style: Basalt's components aren't run through Uniwind (see metro.config.js), so a
      // className here would be dropped and the list below would have no height.
      style={{ flex: 1 }}
      onDrop={(payload) => {
        const file = payload.files.find((f) => f.endsWith('.launchbay'));
        if (file) {
          setDropped(file);
        }
      }}
    >
      <View className="flex-row items-center gap-3 px-4 py-3">
        <View className="flex-1">
          <Text className="text-[15px] font-semibold text-stone-900 dark:text-stone-100">{status.queue?.name}</Text>
          <Text className="text-[11px] text-stone-500 dark:text-stone-400" numberOfLines={1}>
            {queueError ? `can't reach ${host}` : `on ${host}`} · Launchbay {status.version}
            {updateText(status.update)}
          </Text>
        </View>
        <Text className={status.paused ? 'text-stone-500' : 'text-green-700 dark:text-green-400'}>
          ● {status.paused ? 'paused' : 'taking builds'}
        </Text>
        <Button
          label={status.paused ? 'Take builds' : 'Pause'}
          onPress={() => setPaused(token, !status.paused).then(onChanged, onChanged)}
          primary={status.paused}
        />
      </View>
      <ScrollView className="flex-1">
        <BuildingNow building={status.building} now={now} token={token} />
        <JobRows empty="Nothing waiting that this Mac can build." jobs={queue?.upcoming ?? []} title="Up next" />
        <JobRows empty="No builds yet." jobs={queue?.recent ?? []} title="Recent" />
        <Checklist onChanged={recheck} readiness={ready} token={token} />
        <ImportPanel dropped={dropped} onImported={recheck} token={token} />
      </ScrollView>
    </DropTarget>
  );
}
