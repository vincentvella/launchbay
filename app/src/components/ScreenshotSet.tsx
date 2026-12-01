import { Image, Text, View } from 'react-native';

import { blobUrl } from '../api';
import { MAX_SCREENSHOTS, moveScreenshot } from '../screenshots';
import { Button } from './Button';

interface Props {
  /** The set as the store has it, or null before any pull. */
  live: string[] | null;
  hashes: string[];
  label: string;
  onAdd: () => void;
  onChange: (hashes: string[]) => void;
  token: string;
}

/** One Play screenshot set: thumbnails in store order, each movable and removable. */
export function ScreenshotSet({ hashes, label, live, onAdd, onChange, token }: Props) {
  const changed = live !== null && live.join() !== hashes.join();
  return (
    <View className="gap-2">
      <View className="flex-row items-center gap-2">
        <Text className="text-stone-700 dark:text-stone-300">
          {label} ({hashes.length} / {MAX_SCREENSHOTS})
        </Text>
        {changed && <Text className="text-blue-600 dark:text-blue-400">changed</Text>}
        <Button disabled={hashes.length >= MAX_SCREENSHOTS} label="Add…" onPress={onAdd} />
      </View>
      {!!hashes.length && (
        <View className="flex-row flex-wrap gap-3">
          {hashes.map((hash, i) => (
            <View className="items-center gap-1" key={`${i}-${hash}`}>
              <Image
                accessibilityLabel={`${label} ${i + 1}`}
                resizeMode="contain"
                source={{ uri: blobUrl(token, hash) }}
                style={{ borderRadius: 6, height: 120, width: 120 }}
              />
              <View className="flex-row gap-1">
                <Button disabled={!i} label="←" onPress={() => onChange(moveScreenshot(hashes, i, -1))} />
                <Button label="Remove" onPress={() => onChange(hashes.filter((_, j) => j !== i))} />
                <Button
                  disabled={i === hashes.length - 1}
                  label="→"
                  onPress={() => onChange(moveScreenshot(hashes, i, 1))}
                />
              </View>
            </View>
          ))}
        </View>
      )}
    </View>
  );
}
