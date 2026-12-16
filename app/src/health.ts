/** The app's own thread and open-file counts, and its open-file limit. */
export interface Health {
  files: number;
  limit: number;
  threads: number;
}

/** Run from a shell the app started, so $PPID is the app: thread count, open files, the open-file limit. */
export const HEALTH_COMMAND = 'echo $(($(ps -M -p $PPID | wc -l) - 1)) $(($(lsof -p $PPID | wc -l) - 1)) $(ulimit -n)';

/** Past this many threads something is leaking: the app idles near a dozen. */
export const THREAD_WARN = 200;

export function parseHealth(stdout: string): Health | null {
  const [threads, files, limit] = stdout.trim().split(/\s+/).map(Number);
  if (!threads || !files || !limit) {
    return null;
  }
  return { files, limit, threads };
}

/** Why the app may soon crash, or null while it's fine. Running out of open files aborts it. */
export function healthWarning({ files, limit, threads }: Health): string | null {
  if (files >= limit * 0.75) {
    return `Launchbay has ${files} files and connections open, near its limit of ${limit}: something is leaking. Quit and reopen it before it crashes.`;
  }
  if (threads >= THREAD_WARN) {
    return `Launchbay is running ${threads} threads: something is leaking. Quit and reopen it before it crashes.`;
  }
  return null;
}
