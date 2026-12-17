import { resourcePath } from 'basalt-core';
import { useEffect, useRef, useState } from 'react';

import type { RunnerStatus } from './api';
import { bundledCli, installService, runShell } from './api';
import { shellQuote } from './shell';

/**
 * Keeps Launchbay's background service on this app's version. Replacing the app (or an update)
 * leaves the old service running until it restarts, and an older service doesn't answer what this
 * app asks; so when the versions differ, the service is installed again from this app's own copy,
 * once per launch. Returns the version being moved to while that runs, else null.
 */
export function useServiceVersion(status: RunnerStatus | null): string | null {
  const [mine, setMine] = useState<{ cli: string; version: string } | null>(null);
  const tried = useRef(false);
  const [done, setDone] = useState(false);

  useEffect(() => {
    bundledCli(resourcePath()).then(async (cli) => {
      if (!cli) {
        return;
      }
      const { stdout } = await runShell(`${shellQuote(cli)} --version`);
      const version = stdout.trim().split(' ')[1];
      if (version) {
        setMine({ cli, version });
      }
    }, () => undefined);
  }, []);

  const behind = Boolean(status && mine && status.version !== mine.version);
  useEffect(() => {
    if (behind && mine && !tried.current) {
      tried.current = true;
      installService(mine.cli)
        .catch(() => undefined)
        .finally(() => setDone(true));
    }
  }, [behind, mine]);

  // Only while installing: if the service is still behind after, the app carries on with it.
  return behind && !done ? (mine?.version ?? null) : null;
}
