import { useCallback, useEffect, useState } from 'react';

import type { RunnerStatus } from './api';
import { readToken, runnerStatus } from './api';

export type Connection = 'connecting' | 'down' | 'live';

const POLL_MS = 2000;

/** The daemon's token and this Mac's runner status, refreshed every 2 s; `down` when it can't be reached. */
export function useRunner(): { connection: Connection; refresh: () => void; status: RunnerStatus | null; token: string | null } {
  const [token, setToken] = useState<string | null>(null);
  const [status, setStatus] = useState<RunnerStatus | null>(null);
  const [connection, setConnection] = useState<Connection>('connecting');
  const [tick, setTick] = useState(0);

  const refresh = useCallback(() => setTick((t) => t + 1), []);

  useEffect(() => {
    let live = true;
    async function load(): Promise<void> {
      try {
        const t = token ?? (await readToken());
        const s = await runnerStatus(t);
        if (live) {
          setToken(t);
          setStatus(s);
          setConnection('live');
        }
      } catch {
        if (live) {
          // A token from an older daemon, or none yet: read it again next time.
          setToken(null);
          setConnection('down');
        }
      }
    }
    load();
    const timer = setInterval(load, POLL_MS);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, [token, tick]);

  return { connection, refresh, status, token };
}
