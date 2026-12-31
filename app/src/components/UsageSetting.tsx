import { Switch, Text, View } from 'react-native';

interface Props {
  on: boolean | null;
  onChange: (on: boolean) => void;
}

/** Along the bottom of the window; absent in builds that never send anything (src/usage.ts). */
export function UsageSetting({ on, onChange }: Props) {
  if (on === null) {
    return null;
  }
  return (
    <View className="flex-row items-center gap-2 border-t border-stone-200 px-4 py-1.5 dark:border-stone-800">
      <Text className="flex-1 text-[12px] text-stone-500 dark:text-stone-400">
        Share anonymous usage and errors. Never your apps, keys or logs.
      </Text>
      <Switch accessibilityLabel="Share anonymous usage and errors" onValueChange={onChange} value={on} />
    </View>
  );
}
