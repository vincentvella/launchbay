import { dialog } from 'basalt-core';
import { useState } from 'react';
import { Text, TextInput, View } from 'react-native';

import { importFile } from '../api';
import { Button } from './Button';
import { Section } from './Section';

interface Props {
  /** A .launchbay file dropped on the window. */
  dropped: string | null;
  onImported: () => void;
  token: string;
}

/**
 * An app's signing files, secrets and store keys, from `launchbay app export` on another Mac:
 * dropped on the window or chosen here, opened with the passphrase that Mac showed.
 */
export function ImportPanel({ dropped, onImported, token }: Props) {
  const [chosen, setChosen] = useState<string | null>(null);
  const [passphrase, setPassphrase] = useState('');
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<{ error: boolean; text: string } | null>(null);
  const file = chosen ?? dropped;

  async function choose(): Promise<void> {
    const result = await dialog.openFile({ filters: [{ extensions: ['launchbay'], name: 'Launchbay app file' }], title: 'Import an app file' });
    if (!result.canceled && result.paths[0]) {
      setChosen(result.paths[0]);
      setMessage(null);
    }
  }

  async function run(path: string): Promise<void> {
    setBusy(true);
    setMessage(null);
    try {
      const done = await importFile(token, path, passphrase);
      const parts = [
        `${done.files.length} files`,
        `${done.secrets.length} secrets`,
        done.store.length ? done.store.join(' and ') : '',
      ].filter(Boolean);
      setMessage({
        error: false,
        text: `Imported ${parts.join(', ')}${done.restarting ? '. Restarting Launchbay so uploads use them.' : '.'}`,
      });
      setPassphrase('');
      setChosen(null);
      onImported();
    } catch (e) {
      setMessage({ error: true, text: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  }

  return (
    <Section title="Signing and secrets">
      <Text className="text-[12px] text-stone-500 dark:text-stone-400">
        They arrive by themselves when your laptop approves this Mac with the app ticked, encrypted so only this Mac
        can open them. For a Mac approved without them: Launchbay on the laptop, Build Macs, Export, then drop the file
        here or choose it.
      </Text>
      <View className="flex-row items-center gap-2">
        <Button label="Choose file…" onPress={choose} />
        <Text className="flex-1 text-[12px] text-stone-700 dark:text-stone-300" numberOfLines={1}>
          {file ? file.split('/').pop() : 'No file yet'}
        </Text>
      </View>
      {file && (
        <View className="flex-row items-center gap-2">
          <TextInput
            accessibilityLabel="Passphrase"
            autoCapitalize="characters"
            autoCorrect={false}
            className="flex-1 rounded-md border border-stone-300 bg-white px-2 py-1.5 font-mono text-[13px] text-stone-900 dark:border-stone-700 dark:bg-stone-900 dark:text-stone-100"
            onChangeText={setPassphrase}
            placeholder="XXXX-XXXX-XXXX-XXXX-XXXX"
            secureTextEntry
            value={passphrase}
          />
          <Button disabled={busy || !passphrase.trim()} label={busy ? 'Importing…' : 'Import'} onPress={() => run(file)} primary />
        </View>
      )}
      {message && <Text className={message.error ? 'text-red-700 dark:text-red-400' : 'text-green-700 dark:text-green-400'}>{message.text}</Text>}
    </Section>
  );
}
