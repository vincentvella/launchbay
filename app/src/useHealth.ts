import { useEffect, useState } from 'react';

import { runShell } from './api';
import type { Health } from './health';
import { HEALTH_COMMAND, parseHealth } from './health';

const EVERY_MS = 5 * 60_000;

/** The app's thread and open-file counts, read now and every five minutes; null until the first read. */
export function useHealth(): Health | null {
  const [health, setHealth] = useState<Health | null>(null);

  useEffect(() => {
    function read(): void {
      runShell(HEALTH_COMMAND).then(
        ({ stdout }) => setHealth(parseHealth(stdout)),
        () => setHealth(null),
      );
    }
    read();
    const timer = setInterval(read, EVERY_MS);
    return () => clearInterval(timer);
  }, []);

  return health;
}
