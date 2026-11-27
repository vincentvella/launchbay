import { useState } from 'react';
import { Image, Text, View } from 'react-native';

import { iconUrl } from '../api';

interface Props {
  project: string;
  size?: number;
  token: string;
}

/** The app's icon from its app.json, or its initial when it has none. Decorative: the name is always beside it. */
export function ProjectIcon({ project, size = 28, token }: Props) {
  const [failed, setFailed] = useState(false);
  const box = { borderRadius: size * 0.225, height: size, width: size };
  if (failed) {
    return (
      <View
        accessible={false}
        className="items-center justify-center bg-stone-200 dark:bg-stone-700"
        style={box}
      >
        <Text className="font-semibold text-stone-600 dark:text-stone-300" style={{ fontSize: size * 0.45 }}>
          {(project.split('/').pop() ?? '?').charAt(0).toUpperCase()}
        </Text>
      </View>
    );
  }
  return <Image accessible={false} onError={() => setFailed(true)} source={{ uri: iconUrl(token, project) }} style={box} />;
}
