import './global.css';

import { resourcePath, windowControl } from 'basalt-core';
import { useEffect, useState } from 'react';
import { Text, View } from 'react-native';

import type { Job } from './src/api';
import { bundledCli, installService } from './src/api';
import { BuildMacsView } from './src/components/BuildMacsView';
import { Button } from './src/components/Button';
import { HistoryView } from './src/components/HistoryView';
import { JobDetail } from './src/components/JobDetail';
import { JobList } from './src/components/JobList';
import { Banner } from './src/components/Banner';
import { JoinRequests } from './src/components/JoinRequests';
import { healthWarning } from './src/health';
import { ListingsView } from './src/components/ListingsView';
import { UsageSetting } from './src/components/UsageSetting';
import { NewBuildForm } from './src/components/NewBuildForm';
import type { Connection } from './src/useDaemon';
import { useDaemon } from './src/useDaemon';
import { useHealth } from './src/useHealth';
import { isTransientLocation } from './src/install';
import { shellQuote } from './src/shell';
import { useUsage } from './src/usage';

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
  const [cli, setCli] = useState<string | null>(null);
  const [installing, setInstalling] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const transient = isTransientLocation(resourcePath());

  useEffect(() => {
    bundledCli(resourcePath()).then(setCli, () => setCli(null));
  }, []);

  async function install(path: string): Promise<void> {
    setInstalling(true);
    setError(null);
    try {
      const result = await installService(path);
      // On success the daemon starts and this screen goes away when the app reconnects.
      if (result.code !== 0) {
        setError((result.stderr || result.stdout).trim() || `exited with ${result.code}`);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setInstalling(false);
    }
  }

  return (
    <View className="flex-1 items-center justify-center gap-3 px-8">
      <Text className="text-[15px] font-semibold text-stone-900 dark:text-stone-100">
        The launchbay daemon isn&apos;t running
      </Text>
      {cli && transient ? (
        <Text className="max-w-[560px] text-center text-stone-500 dark:text-stone-400">
          Launchbay is running from its disk image, or from a temporary copy macOS made of it. Drag
          it into Applications in Finder and open it from there, then set up the daemon: it runs
          from inside the app, so the app needs a lasting home.
        </Text>
      ) : cli ? (
        <>
          <Text className="max-w-[560px] text-center text-stone-500 dark:text-stone-400">
            Set it up once and it runs at login, restarting if it stops. It takes PATH, JAVA_HOME,
            ANDROID_HOME and any LAUNCHBAY_* settings from your login shell, so builds see the same
            tools your terminal does. Settings you export in one terminal session aren&apos;t seen:
            put them in ~/.zprofile or ~/.zshrc first (or keep upload credentials in the submit
            profile).
          </Text>
          <Button disabled={installing} label={installing ? 'Setting up…' : 'Set up the daemon'} onPress={() => install(cli)} primary />
          {error ? <Text className="max-w-[560px] text-red-700 dark:text-red-400">{error}</Text> : null}
          <Text className="mt-4 text-stone-500 dark:text-stone-400">To use launchbay in a terminal too:</Text>
          <Text selectable className="font-mono text-[12px] text-stone-700 dark:text-stone-300">
            sudo mkdir -p /usr/local/bin && sudo ln -sf {shellQuote(cli)} /usr/local/bin/launchbay
          </Text>
        </>
      ) : (
        <Text className="text-stone-500 dark:text-stone-400">
          Run `launchbay service install` once to keep it running, or `launchbay daemon`. This window reconnects on its own.
        </Text>
      )}
    </View>
  );
}

export default function App() {
  const { connection, jobs, token } = useDaemon();
  const now = useNow();
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [showForm, setShowForm] = useState(false);
  const [view, setView] = useState<'history' | 'jobs' | 'listings' | 'macs'>('jobs');
  const health = useHealth();
  const warning = health && healthWarning(health);
  const [dismissed, setDismissed] = useState(false);
  const down = connection === 'down' && !jobs.length;
  const usage = useUsage(connection === 'connecting' ? null : down ? 'set up' : view);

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
          <Button label="Build Macs" onPress={() => setView('macs')} primary={view === 'macs'} />
        </View>
        <View className="ml-auto flex-row items-center gap-3">
          {health && (
            <Text className={warning ? 'text-[12px] text-orange-700 dark:text-orange-300' : 'text-[12px] text-stone-400'}>
              {health.threads} threads · {health.files} files
            </Text>
          )}
          <Button
            disabled={connection !== 'live'}
            label={showForm ? 'Close' : 'New build'}
            onPress={() => setShowForm((s) => !s)}
            primary={!showForm}
          />
        </View>
      </View>
      {warning && !dismissed && <Banner message={warning} onDismiss={() => setDismissed(true)} />}
      {connection === 'live' && token && <JoinRequests token={token} />}
      {showForm && token && <NewBuildForm onQueued={onQueued} token={token} />}
      {down ? (
        <DaemonDown />
      ) : view === 'history' && token ? (
        <HistoryView jobs={jobs} onSelect={openJob} token={token} />
      ) : view === 'listings' && token ? (
        <ListingsView jobs={jobs} token={token} />
      ) : view === 'macs' && token ? (
        <BuildMacsView token={token} />
      ) : (
        <View className="flex-1 flex-row">
          <View className="w-[380px] border-r border-stone-200 bg-white dark:border-stone-800 dark:bg-stone-900">
            <JobList jobs={jobs} now={now} onSelect={setSelectedId} selectedId={selected?.id ?? null} token={token} />
          </View>
          {selected && token && <JobDetail job={selected} key={selected.id} now={now} onSelect={setSelectedId} token={token} />}
        </View>
      )}
      <UsageSetting on={usage.on} onChange={usage.setOn} />
    </View>
  );
}
