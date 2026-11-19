import { dialog } from 'basalt-core';
import { useState } from 'react';
import { Switch, Text, TextInput, View } from 'react-native';

import { queueBuild } from '../api';
import type { Job, NewBuild } from '../api';
import { Button } from './Button';

const PLATFORMS: { label: string; value: NewBuild['platform'] }[] = [
  { label: 'iOS', value: 'ios' },
  { label: 'Android', value: 'android' },
  { label: 'Both', value: 'all' },
];

const INPUT =
  'rounded-md border border-stone-300 px-2 py-1 text-[13px] text-stone-900 dark:border-stone-700 dark:text-stone-100';
const PLACEHOLDER = 'accent-stone-400 dark:accent-stone-500';

interface ToggleProps {
  label: string;
  onChange: (on: boolean) => void;
  value: boolean;
}

function Toggle({ label, onChange, value }: ToggleProps) {
  return (
    <View className="flex-row items-center gap-1.5">
      <Switch accessibilityLabel={label} onValueChange={onChange} value={value} />
      <Text className="text-stone-900 dark:text-stone-100">{label}</Text>
    </View>
  );
}

interface Props {
  onQueued: (jobs: Job[]) => void;
  token: string;
}

export function NewBuildForm({ onQueued, token }: Props) {
  const [build, setBuild] = useState<NewBuild>({
    apk: false,
    at: '',
    platform: 'all',
    profile: 'production',
    project: '',
    simulator: false,
    submit: false,
  });
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  function update(patch: Partial<NewBuild>): void {
    setBuild((prev) => ({ ...prev, ...patch }));
  }

  async function chooseProject(): Promise<void> {
    const { canceled, paths } = await dialog.openFolder({ title: 'Choose an Expo / React Native app' });
    if (!canceled && paths[0]) {
      update({ project: paths[0] });
    }
  }

  async function submit(): Promise<void> {
    setError(null);
    setBusy(true);
    try {
      onQueued(await queueBuild(token, build));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <View className="gap-2.5 border-b border-stone-200 bg-white p-3.5 dark:border-stone-800 dark:bg-stone-900">
      <View className="flex-row items-center gap-2">
        <TextInput
          accessibilityLabel="Project folder"
          className={`flex-1 font-mono ${INPUT}`}
          onChangeText={(project) => update({ project })}
          placeholder="/path/to/app"
          placeholderTextColorClassName={PLACEHOLDER}
          value={build.project}
        />
        <Button label="Choose…" onPress={chooseProject} />
      </View>
      <View className="flex-row items-center gap-2">
        {PLATFORMS.map((p) => (
          <Button
            key={p.value}
            label={p.label}
            onPress={() => update({ platform: p.value })}
            primary={build.platform === p.value}
          />
        ))}
        <TextInput
          accessibilityLabel="Profile"
          className={`w-[150px] ${INPUT}`}
          onChangeText={(profile) => update({ profile })}
          placeholder="profile"
          placeholderTextColorClassName={PLACEHOLDER}
          value={build.profile}
        />
        <TextInput
          accessibilityLabel="Start at"
          className={`w-[150px] ${INPUT}`}
          onChangeText={(at) => update({ at })}
          placeholder="now, +10m or 21:30"
          placeholderTextColorClassName={PLACEHOLDER}
          value={build.at}
        />
      </View>
      <View className="flex-row items-center gap-4">
        <Toggle label="iOS simulator" onChange={(simulator) => update({ simulator })} value={build.simulator} />
        <Toggle label="Android APK" onChange={(apk) => update({ apk })} value={build.apk} />
        <Toggle label="Submit when built" onChange={(on) => update({ submit: on })} value={build.submit} />
        <View className="ml-auto">
          <Button disabled={busy || !build.project} label="Queue build" onPress={submit} primary />
        </View>
      </View>
      {error && <Text className="text-orange-700 dark:text-orange-400">{error}</Text>}
    </View>
  );
}
