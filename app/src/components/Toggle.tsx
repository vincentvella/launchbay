import { Switch, Text, View } from 'react-native';

interface ToggleProps {
  label: string;
  onChange: (on: boolean) => void;
  value: boolean;
}

export function Toggle({ label, onChange, value }: ToggleProps) {
  return (
    <View className="flex-row items-center gap-1.5">
      <Switch accessibilityLabel={label} onValueChange={onChange} value={value} />
      <Text className="text-stone-900 dark:text-stone-100">{label}</Text>
    </View>
  );
}
