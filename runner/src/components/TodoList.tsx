import { useState } from 'react';
import { Text, View } from 'react-native';

import type { Readiness } from '../api';
import { adoptApp, cloneApp, githubLogin, installTools, runShell } from '../api';
import { shellQuote } from '../shell';
import type { Todo, TodoAction } from '../todo';
import { todos } from '../todo';
import { Button } from './Button';
import { Section } from './Section';

const LABEL: Record<TodoAction['kind'], string> = {
  adopt: 'Build it here',
  clone: 'Clone',
  'install-tools': 'Install',
  'open-github': 'Open GitHub',
  'sign-in': 'Sign in',
};

interface Props {
  onChanged: () => void;
  readiness: Readiness;
  token: string;
}

/** What this Mac still needs, one line per fix, each with the button that does it where there is one. */
export function TodoList({ onChanged, readiness, token }: Props) {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const list = todos(readiness);

  async function run(todo: Todo, action: TodoAction): Promise<void> {
    setBusy(todo.id);
    setError(null);
    try {
      if (action.kind === 'install-tools') {
        await installTools(token);
      } else if (action.kind === 'sign-in') {
        const { url } = await githubLogin(token);
        await runShell(`open ${shellQuote(url)}`);
      } else if (action.kind === 'open-github') {
        await runShell(`open ${shellQuote(action.url)}`);
      } else if (action.kind === 'clone') {
        await cloneApp(token, action.key);
      } else {
        await adoptApp(token, action.key);
      }
      onChanged();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  }

  if (!list.length) {
    return (
      <Section title="To do">
        <Text className="text-[13px] text-stone-500 dark:text-stone-400">Nothing. This Mac has what your apps need.</Text>
      </Section>
    );
  }
  return (
    <Section title="To do">
      {list.map((t) => (
        <View className="flex-row items-center gap-3" key={t.id}>
          <View className="w-[3px] self-stretch rounded-full bg-amber-500" />
          <View className="flex-1 gap-0.5 py-0.5">
            <Text className="text-[14px] text-stone-900 dark:text-stone-100">{t.title}</Text>
            {t.detail && <Text className="text-[12px] leading-[17px] text-stone-500 dark:text-stone-400">{t.detail}</Text>}
          </View>
          {t.action && (
            <Button
              disabled={busy !== null}
              label={busy === t.id ? '…' : LABEL[t.action.kind]}
              onPress={() => t.action && run(t, t.action)}
              primary={t.action.kind === 'sign-in' || t.action.kind === 'install-tools'}
            />
          )}
        </View>
      ))}
      {error && <Text className="text-[12px] text-red-700 dark:text-red-400">{error}</Text>}
    </Section>
  );
}
