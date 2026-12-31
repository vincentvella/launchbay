import './global.css';

import { windowControl } from 'basalt-core';
import { useEffect, useState } from 'react';
import { Text, View } from 'react-native';

import { Dashboard } from './src/components/Dashboard';
import { ErrorScreen } from './src/components/ErrorScreen';
import { JoinView } from './src/components/JoinView';
import { SetUpDaemon } from './src/components/SetUpDaemon';
import { UsageSetting } from './src/components/UsageSetting';
import { WaitingView } from './src/components/WaitingView';
import { useJsUpdate } from './src/useJsUpdate';
import { useRunner } from './src/useRunner';
import { useServiceVersion } from './src/useServiceVersion';
import { useUsage } from './src/usage';

function useNow(): number {
  const [now, setNow] = useState(() => Math.floor(Date.now() / 1000));
  useEffect(() => {
    const timer = setInterval(() => setNow(Math.floor(Date.now() / 1000)), 1000);
    return () => clearInterval(timer);
  }, []);
  return now;
}

/** Launchbay Runner: a build Mac's own small window, set up and watched without the terminal. */
export default function App() {
  const { connection, refresh, status, token } = useRunner();
  const moving = useServiceVersion(status);
  const jsUpdate = useJsUpdate();
  const now = useNow();

  useEffect(() => {
    windowControl.setMinimumSize(420, 520);
    windowControl.setSize(460, 680);
  }, []);

  const joining = status?.joining;
  const usage = useUsage(
    connection === 'connecting' || moving
      ? null
      : connection === 'down' || !token || !status
        ? 'set up'
        : status.queue
          ? 'dashboard'
          : joining?.status === 'waiting'
            ? 'waiting'
            : 'join',
  );
  return (
    <ErrorScreen>
      <View className="flex-1 bg-stone-50 dark:bg-stone-950">
      {connection === 'connecting' ? (
        <View className="flex-1 items-center justify-center">
          <Text className="text-stone-500">Connecting…</Text>
        </View>
      ) : moving ? (
        <View className="flex-1 items-center justify-center px-8">
          <Text className="text-center text-stone-500">Restarting Launchbay&apos;s background service on {moving}…</Text>
        </View>
      ) : connection === 'down' || !token || !status ? (
        <SetUpDaemon />
      ) : status.queue ? (
        <Dashboard jsUpdate={jsUpdate} now={now} onChanged={refresh} status={status} token={token} />
      ) : joining?.status === 'waiting' ? (
        <WaitingView code={joining.code} />
      ) : (
        <JoinView failed={joining?.status === 'failed' ? joining.error : null} onStarted={refresh} token={token} />
      )}
      <UsageSetting on={usage.on} onChange={usage.setOn} />
      </View>
    </ErrorScreen>
  );
}
