import { useEffect, useState } from 'react';
import { View } from 'react-native';

import type { PendingJoin } from '../api';
import { approveJoin, listJoins } from '../api';
import { Banner } from './Banner';

interface Props {
  token: string;
}

/** How often the app asks the daemon; the daemon itself checks the queue every 15 s. */
const REFRESH_MS = 5000;

/**
 * Macs asking to join this Mac's shared build queue, each with an Approve button. The code is
 * shown so the person approves the Mac they're setting up, not another one asking at the same time.
 */
export function JoinRequests({ token }: Props) {
  const [joins, setJoins] = useState<PendingJoin[]>([]);
  const [dismissed, setDismissed] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    async function load(): Promise<void> {
      try {
        const list = await listJoins(token);
        if (live) {
          setJoins(list);
        }
      } catch {
        // An older daemon, or one restarting: nothing to show.
      }
    }
    load();
    const timer = setInterval(load, REFRESH_MS);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, [token]);

  async function approve(join: PendingJoin): Promise<void> {
    setError(null);
    try {
      await approveJoin(token, join.code);
      setJoins((all) => all.filter((j) => j.code !== join.code));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  const shown = joins.filter((j) => !dismissed.includes(j.code));
  if (!shown.length && !error) {
    return null;
  }
  return (
    <View>
      {shown.map((join) => (
        <Banner
          action={{ label: 'Approve', onPress: () => approve(join) }}
          key={join.code}
          message={`${join.name} wants to join your build queue${join.kind === 'client' ? ' to queue and watch builds' : ' and take builds'}. Approve it only if it shows ${join.code}.`}
          onDismiss={() => setDismissed((d) => [...d, join.code])}
        />
      ))}
      {error && <Banner message={`Couldn't approve: ${error}`} onDismiss={() => setError(null)} />}
    </View>
  );
}
