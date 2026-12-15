import { Text, View } from 'react-native';

interface Props {
  code: string;
}

/** While a Mac on the queue approves this one: the code to check there. */
export function WaitingView({ code }: Props) {
  return (
    <View className="flex-1 items-center justify-center gap-4 px-8">
      <Text className="text-[17px] font-semibold text-stone-900 dark:text-stone-100">Approve this Mac on your laptop</Text>
      <Text className="text-center text-stone-500 dark:text-stone-400">
        Launchbay there shows a banner. Approve it if it shows this code:
      </Text>
      <Text accessibilityLabel={`Code ${code}`} className="font-mono text-[34px] font-semibold tracking-widest text-stone-900 dark:text-stone-100">
        {code}
      </Text>
      <Text className="text-[12px] text-stone-500 dark:text-stone-400">Waiting, for up to 10 minutes…</Text>
    </View>
  );
}
