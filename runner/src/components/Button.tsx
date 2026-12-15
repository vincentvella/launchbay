import { Pressable, Text } from 'react-native';

interface Props {
  disabled?: boolean;
  label: string;
  onPress: () => void;
  primary?: boolean;
}

export function Button({ disabled, label, onPress, primary }: Props) {
  const look = primary
    ? 'border-blue-600 bg-blue-600 dark:border-blue-500 dark:bg-blue-500'
    : 'border-stone-300 bg-white dark:border-stone-700 dark:bg-stone-800';
  return (
    <Pressable
      accessibilityLabel={label}
      accessibilityRole="button"
      className={`rounded-md border px-3 py-1.5 active:opacity-70 ${look} ${disabled ? 'opacity-40' : ''}`}
      disabled={disabled}
      // macOS VoiceOver (and AXPress) activates through onAccessibilityTap, not onPress.
      onAccessibilityTap={disabled ? undefined : onPress}
      onPress={onPress}
    >
      <Text className={`text-[13px] font-medium ${primary ? 'text-white' : 'text-stone-900 dark:text-stone-100'}`}>
        {label}
      </Text>
    </Pressable>
  );
}
