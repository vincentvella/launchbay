import { Text, View } from 'react-native';

import type { AppReadiness } from '../api';
import { appName } from '../format';
import type { Cell } from '../todo';
import { cell } from '../todo';
import { Section } from './Section';

const WORD: Record<Cell, string> = {
  missing: 'Folder gone',
  'needs keys': 'Needs keys',
  'needs tools': 'Needs tools',
  ready: 'Ready',
};

const COLOR: Record<Cell, string> = {
  missing: 'text-red-700 dark:text-red-400',
  'needs keys': 'text-amber-700 dark:text-amber-400',
  'needs tools': 'text-amber-700 dark:text-amber-400',
  ready: 'text-green-700 dark:text-green-400',
};

const COLUMN = 'w-[92px]';

function Status({ value }: { value: Cell }) {
  return <Text className={`${COLUMN} text-[13px] font-medium ${COLOR[value]}`}>{WORD[value]}</Text>;
}

interface Props {
  apps: AppReadiness[];
  /** Apps on the queue setting themselves up from GitHub. */
  arriving: string[];
}

/** Each app this Mac builds, and whether it can build it for iOS and for Android right now. */
export function AppGrid({ apps, arriving }: Props) {
  const header = (
    <View className="flex-row">
      <Text className={`${COLUMN} text-[12px] text-stone-500 dark:text-stone-400`}>iOS</Text>
      <Text className={`${COLUMN} text-[12px] text-stone-500 dark:text-stone-400`}>Android</Text>
    </View>
  );
  return (
    <Section right={apps.length ? header : undefined} title="Your apps">
      {apps.map((a) => (
        <View accessibilityLabel={`${appName(a.key)}: iOS ${WORD[cell(a.ios)]}, Android ${WORD[cell(a.android)]}`} className="flex-row items-baseline" key={a.key}>
          <Text className="flex-1 text-[15px] text-stone-900 dark:text-stone-100" numberOfLines={1}>
            {appName(a.key)}
          </Text>
          <Status value={cell(a.ios)} />
          <Status value={cell(a.android)} />
        </View>
      ))}
      {arriving.map((key) => (
        <View className="flex-row items-baseline" key={key}>
          <Text className="flex-1 text-[15px] text-stone-500 dark:text-stone-400" numberOfLines={1}>
            {appName(key)}
          </Text>
          <Text className="w-[184px] text-[13px] text-stone-500 dark:text-stone-400">Cloning from GitHub…</Text>
        </View>
      ))}
      {!apps.length && !arriving.length && (
        <Text className="text-[13px] text-stone-500 dark:text-stone-400">
          None yet. Sign in to GitHub below and your apps on the queue set themselves up here.
        </Text>
      )}
    </Section>
  );
}
