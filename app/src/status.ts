import type { JobStatus } from './api';

export const STATUS_TEXT: Record<JobStatus, string> = {
  canceled: 'text-stone-500 dark:text-stone-400',
  failed: 'text-orange-700 dark:text-orange-400',
  queued: 'text-amber-700 dark:text-amber-300',
  running: 'text-blue-600 dark:text-blue-400',
  succeeded: 'text-green-700 dark:text-green-400',
};

export const STATUS_DOT: Record<JobStatus, string> = {
  canceled: 'bg-stone-400',
  failed: 'bg-orange-600 dark:bg-orange-400',
  queued: 'bg-amber-500 dark:bg-amber-300',
  running: 'bg-blue-600 dark:bg-blue-400',
  succeeded: 'bg-green-600 dark:bg-green-400',
};
