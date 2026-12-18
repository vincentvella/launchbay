import { DropTarget } from 'basalt-core';
import { useCallback, useEffect, useState } from 'react';
import { ScrollView, Text, View } from 'react-native';

import type { QueueView, Readiness, RunnerStatus } from '../api';
import { queueView, readiness as loadReadiness, setPaused } from '../api';
import { jsUpdateText, updateText } from '../format';
import type { JsUpdate } from '../useJsUpdate';
import { AppGrid } from './AppGrid';
import { BuildingNow } from './BuildingNow';
import { Button } from './Button';
import { ImportPanel } from './ImportPanel';
import { JobRows } from './JobRows';
import { TodoList } from './TodoList';

interface Props {
  jsUpdate: JsUpdate;
  now: number;
  onChanged: () => void;
  status: RunnerStatus;
  token: string;
}

const QUEUE_MS = 5000;
const READINESS_MS = 30000;

/** This Mac on the queue: whether it takes builds, what it's building, what's next, what it lacks. */
export function Dashboard({ jsUpdate, now, onChanged, status, token }: Props) {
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

  const address = status.queue?.url.replace(/^https?:\/\//, '') ?? '';
  // launchbay-queue.you.workers.dev reads as launchbay-queue; an address like 127.0.0.1:8787 stays whole.
  const host = /^[\d.:]+$/.test(address) ? address : address.split('.')[0];
  const arriving = ready?.missing.filter((m) => m.auto && !m.error).map((m) => m.key) ?? [];
  const update = [updateText(status.update), jsUpdateText(jsUpdate)].filter(Boolean).join('. ');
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
      <View className="flex-row items-start gap-3 px-5 pb-4 pt-4">
        <View className="flex-1 gap-1">
          <Text className="text-[20px] font-semibold text-stone-900 dark:text-stone-100" numberOfLines={1}>
            {status.queue?.name}
          </Text>
          <Text className={queueError ? 'text-[13px] text-red-700 dark:text-red-400' : status.paused ? 'text-[13px] text-stone-500' : 'text-[13px] text-green-700 dark:text-green-400'}>
            {queueError ? `Can't reach ${host}` : status.paused ? `Paused, not taking builds from ${host}` : `Taking builds from ${host}`}
          </Text>
          <Text className="text-[12px] text-stone-500 dark:text-stone-400">
            Launchbay {status.version}
            {update ? `. ${update}` : ''}
          </Text>
        </View>
        <Button
          label={status.paused ? 'Take builds' : 'Pause'}
          onPress={() => setPaused(token, !status.paused).then(onChanged, onChanged)}
          primary={status.paused}
        />
      </View>
      <ScrollView className="flex-1 border-t border-stone-200 dark:border-stone-800">
        <BuildingNow building={status.building} now={now} token={token} waiting={queue?.upcoming.length ?? 0} />
        {ready && <AppGrid apps={ready.apps} arriving={arriving} />}
        {ready && <TodoList onChanged={recheck} readiness={ready} token={token} />}
        <JobRows jobs={queue?.upcoming ?? []} title="Up next" />
        <JobRows jobs={queue?.recent ?? []} title="Recent" />
        <ImportPanel dropped={dropped} onImported={recheck} token={token} />
      </ScrollView>
    </DropTarget>
  );
}
