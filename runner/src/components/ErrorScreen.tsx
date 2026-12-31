import { Component } from 'react';
import type { ReactNode } from 'react';
import { Text, View } from 'react-native';

import { captureError } from '../usage';

interface Props {
  children: ReactNode;
}

interface State {
  error: Error | null;
}

/** Shows what went wrong instead of an empty grey window when a screen throws. */
export class ErrorScreen extends Component<Props, State> {
  public state: State = { error: null };

  public static getDerivedStateFromError(error: Error): State {
    return { error };
  }

  public componentDidCatch(error: Error): void {
    captureError(error);
  }

  public render(): ReactNode {
    if (!this.state.error) {
      return this.props.children;
    }
    return (
      <View className="flex-1 justify-center gap-2 bg-stone-50 px-8 dark:bg-stone-950">
        <Text className="text-[15px] font-semibold text-stone-900 dark:text-stone-100">Launchbay Runner hit a problem</Text>
        <Text className="font-mono text-[12px] text-red-700 dark:text-red-400">{this.state.error.message}</Text>
        <Text className="text-stone-500 dark:text-stone-400">Quit and reopen it. If it keeps happening, restart this Mac.</Text>
      </View>
    );
  }
}
