import { Pressable, Text, View } from 'react-native';

interface Props {
  apps: { name: string; project: string }[];
  /** Text classes for the app names, to suit where the picker sits. */
  className?: string;
  onChange: (picked: string[]) => void;
  picked: string[];
}

/** The apps whose keys to send, as checkboxes; none ticked until the person ticks them. */
export function AppPicker({ apps, className = 'text-stone-900 dark:text-stone-100', onChange, picked }: Props) {
  function toggle(project: string): void {
    onChange(picked.includes(project) ? picked.filter((p) => p !== project) : [...picked, project]);
  }
  return (
    <View className="flex-row flex-wrap items-center gap-x-4 gap-y-1">
      {apps.map((a) => {
        const on = picked.includes(a.project);
        return (
          <Pressable
            accessibilityLabel={`Send ${a.name}'s keys`}
            accessibilityRole="checkbox"
            accessibilityState={{ checked: on }}
            key={a.project}
            onAccessibilityTap={() => toggle(a.project)}
            onPress={() => toggle(a.project)}
          >
            <Text className={`text-[13px] ${className}`}>
              {on ? '☑' : '☐'} {a.name}
            </Text>
          </Pressable>
        );
      })}
    </View>
  );
}
