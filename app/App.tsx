import './global.css';

import { windowControl } from 'basalt-core';
import { useEffect, useState } from 'react';
import { Text, View } from 'react-native';

import type { Job } from './src/api';
import { Button } from './src/components/Button';
import { HistoryView } from './src/components/HistoryView';
import { JobDetail } from './src/components/JobDetail';
import { JobList } from './src/components/JobList';
import { ListingsView } from './src/components/ListingsView';
import { NewBuildForm } from './src/components/NewBuildForm';
import type { Connection } from './src/useDaemon';
import { useDaemon } from './src/useDaemon';

const CONNECTION_LABEL: Record<Connection, string> = {
  connecting: 'connecting…',
  down: 'daemon not running',
  live: 'live',
};

function useNow(): number {
  const [now, setNow] = useState(() => Math.floor(Date.now() / 1000));
  useEffect(() => {
    const timer = setInterval(() => setNow(Math.floor(Date.now() / 1000)), 1000);
    return () => clearInterval(timer);
  }, []);
  return now;
}

function DaemonDown() {
  return (
    <View className="flex-1 items-center justify-center gap-2">
      <Text className="text-[15px] font-semibold text-stone-900 dark:text-stone-100">
        The launchbay daemon isn&apos;t running
      </Text>
      <Text className="text-stone-500 dark:text-stone-400">
        Run `launchbay service install` once to keep it running, or `launchbay daemon`. This window reconnects on its own.
      </Text>
    </View>
  );
}

export default function App() {
  const { connection, jobs, token } = useDaemon();
  const now = useNow();
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [showForm, setShowForm] = useState(false);
  const [view, setView] = useState<'history' | 'jobs' | 'listings'>('jobs');

  useEffect(() => {
    windowControl.setMinimumSize(900, 560);
    windowControl.setSize(1180, 760);
    windowControl.center();
  }, []);

  const selected = jobs.find((j) => j.id === selectedId) ?? jobs[0] ?? null;

  function onQueued(queued: Job[]): void {
    setShowForm(false);
    setSelectedId(queued[0]?.id ?? null);
  }

  function openJob(id: number): void {
    setSelectedId(id);
    setView('jobs');
  }

  return (
    <View className="flex-1 bg-stone-50 dark:bg-stone-950">
      <View className="flex-row items-center gap-3 border-b border-stone-200 px-4 py-2.5 dark:border-stone-800">
        <Text className="text-[15px] font-semibold text-stone-900 dark:text-stone-100">Launchbay</Text>
        <Text className={connection === 'live' ? 'text-green-700 dark:text-green-400' : 'text-stone-500'}>
          ● {CONNECTION_LABEL[connection]}
        </Text>
        <View className="ml-6 flex-row gap-1">
          <Button label="Jobs" onPress={() => setView('jobs')} primary={view === 'jobs'} />
          <Button label="History" onPress={() => setView('history')} primary={view === 'history'} />
          <Button label="Store listings" onPress={() => setView('listings')} primary={view === 'listings'} />
        </View>
        <View className="ml-auto">
          <Button
            disabled={connection !== 'live'}
            label={showForm ? 'Close' : 'New build'}
            onPress={() => setShowForm((s) => !s)}
            primary={!showForm}
          />
        </View>
      </View>
      {showForm && token && <NewBuildForm onQueued={onQueued} token={token} />}
      {connection === 'down' && !jobs.length ? (
        <DaemonDown />
      ) : view === 'history' && token ? (
        <HistoryView jobs={jobs} onSelect={openJob} token={token} />
      ) : view === 'listings' && token ? (
        <ListingsView jobs={jobs} token={token} />
      ) : (
        <View className="flex-1 flex-row">
          <View className="w-[380px] border-r border-stone-200 bg-white dark:border-stone-800 dark:bg-stone-900">
            <JobList jobs={jobs} now={now} onSelect={setSelectedId} selectedId={selected?.id ?? null} token={token} />
          </View>
          {selected && token && <JobDetail job={selected} key={selected.id} now={now} onSelect={setSelectedId} token={token} />}
        </View>
      )}
    </View>
  );
}
