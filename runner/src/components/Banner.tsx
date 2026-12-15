import { Pressable, Text, View } from 'react-native';

import { Button } from './Button';

interface Props {
  action?: { label: string; onPress: () => void };
  message: string;
  onDismiss: () => void;
}

/** A problem worth reading, said plainly, with an optional fix and a way to dismiss it. */
export function Banner({ action, message, onDismiss }: Props) {
  return (
    <View
      accessibilityRole="alert"
      className="mx-4 mt-2 flex-row items-center gap-3 rounded-md border border-orange-300 bg-orange-50 px-3 py-2 dark:border-orange-900 dark:bg-orange-950"
    >
      <Text className="flex-1 text-[13px] text-orange-900 dark:text-orange-200">{message}</Text>
      {action && <Button label={action.label} onPress={action.onPress} />}
      <Pressable
        accessibilityLabel="Dismiss"
        accessibilityRole="button"
        hitSlop={8}
        onAccessibilityTap={onDismiss}
        onPress={onDismiss}
      >
        <Text className="text-[15px] text-orange-900 dark:text-orange-200">✕</Text>
      </Pressable>
    </View>
  );
}
