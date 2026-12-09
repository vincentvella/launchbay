import { dialog } from 'basalt-core';
import { useState } from 'react';
import { Text, TextInput, View } from 'react-native';

import { queueBuild } from '../api';
import type { Job, NewBuild } from '../api';
import { Button } from './Button';
import { ProjectIcon } from './ProjectIcon';
import { INPUT, PLACEHOLDER } from './styles';
import { Toggle } from './Toggle';

const PLATFORMS: { label: string; value: NewBuild['platform'] }[] = [
  { label: 'iOS', value: 'ios' },
  { label: 'Android', value: 'android' },
  { label: 'Both', value: 'all' },
];

interface Props {
  onQueued: (jobs: Job[]) => void;
  token: string;
}

export function NewBuildForm({ onQueued, token }: Props) {
  const [build, setBuild] = useState<NewBuild>({
    apk: false,
    at: '',
    notes: '',
    notes_language: 'en-US',
    platform: 'all',
    profile: 'production',
    project: '',
    release: false,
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
      // Notes typed before "Submit when built" was turned off are not for anything.
      onQueued(await queueBuild(token, build.submit ? build : { ...build, notes: '' }));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <View className="gap-2.5 border-b border-stone-200 bg-white p-3.5 dark:border-stone-800 dark:bg-stone-900">
      <View className="flex-row items-center gap-2">
        {!!build.project && <ProjectIcon key={build.project} project={build.project} token={token} />}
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
        <Toggle
          label="Release (OTA update if native is unchanged)"
          onChange={(release) => update({ release, simulator: release ? false : build.simulator })}
          value={build.release}
        />
        <Toggle
          label="iOS simulator"
          onChange={(simulator) => update({ simulator, release: simulator ? false : build.release })}
          value={build.simulator}
        />
        <Toggle label="Android APK" onChange={(apk) => update({ apk })} value={build.apk} />
        <Toggle label="Submit when built" onChange={(on) => update({ submit: on })} value={build.submit} />
        <View className="ml-auto">
          <Button
            disabled={busy || !build.project}
            label={build.release ? 'Queue release' : 'Queue build'}
            onPress={submit}
            primary
          />
        </View>
      </View>
      {build.submit && (
        <View className="gap-2">
          <View className="flex-row items-center gap-2">
            <Text className="text-stone-900 dark:text-stone-100">
              Release notes, or What to Test on TestFlight (optional), in
            </Text>
            <TextInput
              accessibilityLabel="Notes language"
              className={`w-[90px] font-mono ${INPUT}`}
              onChangeText={(language) => update({ notes_language: language })}
              placeholder="en-US"
              placeholderTextColorClassName={PLACEHOLDER}
              value={build.notes_language}
            />
          </View>
          <TextInput
            accessibilityLabel="Release notes"
            className={`min-h-[64px] ${INPUT}`}
            multiline
            onChangeText={(notes) => update({ notes })}
            placeholder="What's new in this release"
            placeholderTextColorClassName={PLACEHOLDER}
            value={build.notes}
          />
        </View>
      )}
      {error && <Text className="text-orange-700 dark:text-orange-400">{error}</Text>}
    </View>
  );
}
