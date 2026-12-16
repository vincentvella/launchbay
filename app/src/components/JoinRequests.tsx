import { useEffect, useState } from 'react';
import { View } from 'react-native';

import type { PendingJoin } from '../api';
import { approveJoin, listJoins, listSendable } from '../api';
import { Banner } from './Banner';
import { JoinRequest } from './JoinRequest';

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
  const [notice, setNotice] = useState<string | null>(null);
  const [apps, setApps] = useState<{ name: string; project: string }[]>([]);

  useEffect(() => {
    listSendable(token).then(setApps, () => setApps([]));
  }, [token]);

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

  async function approve(join: PendingJoin, send: string[]): Promise<void> {
    setError(null);
    try {
      const done = await approveJoin(token, join.code, send);
      setJoins((all) => all.filter((j) => j.code !== join.code));
      setNotice(
        done.sent.length
          ? `${done.name} is on your queue; its keys for ${done.sent.length} app${done.sent.length > 1 ? 's' : ''} are on their way, encrypted for it alone.`
          : `${done.name} is on your queue.`,
      );
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  const shown = joins.filter((j) => !dismissed.includes(j.code));
  if (!shown.length && !error && !notice) {
    return null;
  }
  return (
    <View>
      {shown.map((join) => (
        <JoinRequest
          apps={apps}
          join={join}
          key={join.code}
          onApprove={(send) => approve(join, send)}
          onDismiss={() => setDismissed((d) => [...d, join.code])}
        />
      ))}
      {notice && <Banner message={notice} onDismiss={() => setNotice(null)} />}
      {error && <Banner message={`Couldn't approve: ${error}`} onDismiss={() => setError(null)} />}
    </View>
  );
}
