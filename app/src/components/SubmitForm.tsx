import { useState } from 'react';
import { Text, TextInput, View } from 'react-native';

import { queueSubmit } from '../api';
import type { Job } from '../api';
import { argAfter } from '../format';
import { Button } from './Button';
import { INPUT, PLACEHOLDER } from './styles';

interface Props {
  job: Job;
  onQueued: (job: Job) => void;
  token: string;
}

/** Queues the build's store upload, with optional release notes (Play) or What to Test (TestFlight). */
export function SubmitForm({ job, onQueued, token }: Props) {
  const [notes, setNotes] = useState('');
  const [language, setLanguage] = useState('en-US');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const ios = argAfter(job.cmd, '--platform') === 'ios';

  async function submit(): Promise<void> {
    setError(null);
    setBusy(true);
    try {
      onQueued(await queueSubmit(token, job.id, notes.trim() ? { language: language.trim(), notes } : undefined));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <View className="gap-2 rounded-md border border-stone-200 p-3 dark:border-stone-800">
      <View className="flex-row items-center gap-2">
        <Text className="text-stone-900 dark:text-stone-100">
          {ios ? 'What to Test on TestFlight (optional), in' : 'Release notes (optional), in'}
        </Text>
        <TextInput
          accessibilityLabel="Notes language"
          className={`w-[90px] font-mono ${INPUT}`}
          onChangeText={setLanguage}
          placeholder="en-US"
          placeholderTextColorClassName={PLACEHOLDER}
          value={language}
        />
        <View className="ml-auto">
          <Button disabled={busy || (!!notes.trim() && !language.trim())} label="Queue upload" onPress={submit} primary />
        </View>
      </View>
      <TextInput
        accessibilityLabel="Release notes"
        className={`min-h-[64px] ${INPUT}`}
        multiline
        onChangeText={setNotes}
        placeholder={ios ? 'What testers should try' : "What's new in this release"}
        placeholderTextColorClassName={PLACEHOLDER}
        value={notes}
      />
      {error && <Text className="text-orange-700 dark:text-orange-400">{error}</Text>}
    </View>
  );
}
