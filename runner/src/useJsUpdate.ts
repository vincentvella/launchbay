import { checkForUpdate, currentUpdate, fetchUpdate } from 'basalt-updates';
import type { Update } from 'basalt-updates';
import { useEffect, useState } from 'react';

/** The JavaScript update this window runs, and one staged for its next launch, if any. */
export interface JsUpdate {
  running: Update | null;
  staged: Update | null;
}

/**
 * Checks for a JavaScript update once, when the window opens, and downloads one
 * if there is: it runs the next time the window opens. A failure (offline, a
 * development run, a download that didn't verify) only goes to the log; the
 * app runs on regardless.
 */
export function useJsUpdate(): JsUpdate {
  const [staged, setStaged] = useState<Update | null>(null);

  useEffect(() => {
    let live = true;
    checkForUpdate()
      .then((check) => (check.available ? fetchUpdate() : null))
      .then((update) => {
        if (live && update) {
          setStaged(update);
        }
      })
      .catch((error: unknown) => console.warn('updates:', error instanceof Error ? error.message : String(error)));
    return () => {
      live = false;
    };
  }, []);

  let running: Update | null = null;
  try {
    running = currentUpdate();
  } catch {
    // No updates module in this host: a build from before basalt-updates.
  }
  return { running, staged };
}
