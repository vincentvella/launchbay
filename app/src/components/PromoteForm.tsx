import { useState } from 'react';
import { Text, TextInput, View } from 'react-native';

import { queuePromote } from '../api';
import type { Job } from '../api';
import { argAfter } from '../format';
import type { PromoteFields } from '../promote';
import { platformOf, toPromote } from '../promote';
import { Button } from './Button';
import { INPUT, PLACEHOLDER } from './styles';
import { Toggle } from './Toggle';

interface Props {
  job: Job;
  onQueued: (job: Job) => void;
  token: string;
}
/** Queues `launchbay promote` for the job's app: a Play track move or rollout, or iOS App Review. */
export function PromoteForm({ job, onQueued, token }: Props) {
  const platform = platformOf(job) ?? 'android';
  const [fields, setFields] = useState<PromoteFields>({
    at: '',
    draft: false,
    // After a promote, carry on from where it put the release (to widen a rollout or move it on).
    from: job.cmd[1] === 'run-promote' ? argAfter(job.cmd, '--to') : 'internal',
    number: '',
    rollout: '',
    to: 'production',
  });
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  function update(patch: Partial<PromoteFields>): void {
    setFields((prev) => ({ ...prev, ...patch }));
  }

  async function submit(): Promise<void> {
    const promote = toPromote(job, platform, fields);
    if (typeof promote === 'string') {
      setError(promote);
      return;
    }
    setError(null);
    setBusy(true);
    try {
      onQueued(await queuePromote(token, promote));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  const at = (
    <TextInput
      accessibilityLabel="Start at"
      className={`w-[150px] ${INPUT}`}
      onChangeText={(value) => update({ at: value })}
      placeholder="now, +10m or 21:30"
      placeholderTextColorClassName={PLACEHOLDER}
      value={fields.at}
    />
  );

  return (
    <View className="gap-2 rounded-md border border-stone-200 p-3 dark:border-stone-800">
      {platform === 'ios' ? (
        <View className="flex-row items-center gap-2">
          <Text className="text-stone-900 dark:text-stone-100">Send to App Review:</Text>
          <TextInput
            accessibilityLabel="Build number"
            className={`w-[170px] ${INPUT}`}
            onChangeText={(value) => update({ number: value })}
            placeholder="newest processed build"
            placeholderTextColorClassName={PLACEHOLDER}
            value={fields.number}
          />
          {at}
          <View className="ml-auto">
            <Button disabled={busy} label="Queue promote" onPress={submit} primary />
          </View>
        </View>
      ) : (
        <View className="flex-row flex-wrap items-center gap-2">
          <Text className="text-stone-900 dark:text-stone-100">From</Text>
          <TextInput
            accessibilityLabel="From track"
            className={`w-[110px] ${INPUT}`}
            editable={!fields.number.trim()}
            onChangeText={(value) => update({ from: value })}
            placeholder="internal"
            placeholderTextColorClassName={PLACEHOLDER}
            value={fields.from}
          />
          <Text className="text-stone-900 dark:text-stone-100">or version code</Text>
          <TextInput
            accessibilityLabel="Version code"
            className={`w-[90px] ${INPUT}`}
            onChangeText={(value) => update({ number: value })}
            placeholder="newest"
            placeholderTextColorClassName={PLACEHOLDER}
            value={fields.number}
          />
          <Text className="text-stone-900 dark:text-stone-100">to</Text>
          <TextInput
            accessibilityLabel="To track"
            className={`w-[110px] ${INPUT}`}
            onChangeText={(value) => update({ to: value })}
            placeholder="production"
            placeholderTextColorClassName={PLACEHOLDER}
            value={fields.to}
          />
          <TextInput
            accessibilityLabel="Rollout"
            className={`w-[110px] ${INPUT}`}
            onChangeText={(value) => update({ rollout: value })}
            placeholder="rollout, e.g. 0.1"
            placeholderTextColorClassName={PLACEHOLDER}
            value={fields.rollout}
          />
          {at}
          <Toggle label="Draft" onChange={(draft) => update({ draft })} value={fields.draft} />
          <View className="ml-auto">
            <Button disabled={busy || !fields.to.trim()} label="Queue promote" onPress={submit} primary />
          </View>
        </View>
      )}
      {error && <Text className="text-orange-700 dark:text-orange-400">{error}</Text>}
    </View>
  );
}
