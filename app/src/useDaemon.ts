import { useEffect, useState } from 'react';

import { readToken, socketUrl } from './api';
import type { DaemonEvent, Job } from './api';

export type Connection = 'connecting' | 'down' | 'live';

export interface DaemonState {
  connection: Connection;
  jobs: Job[];
  token: string | null;
}

const RETRY_MS = 2000;

function upsert(jobs: Job[], job: Job): Job[] {
  return [job, ...jobs.filter((j) => j.id !== job.id)].sort((a, b) => b.id - a.id);
}

function applyEvent(jobs: Job[], event: DaemonEvent): Job[] {
  return event.type === 'snapshot' ? event.jobs : upsert(jobs, event.job);
}

/** The job list, live from the daemon's /events socket; reconnects whenever the daemon goes away. */
export function useDaemon(): DaemonState {
  const [token, setToken] = useState<string | null>(null);
  const [connection, setConnection] = useState<Connection>('connecting');
  const [jobs, setJobs] = useState<Job[]>([]);

  useEffect(() => {
    let stopped = false;
    let socket: WebSocket | null = null;
    let timer: ReturnType<typeof setTimeout> | null = null;

    async function connect(): Promise<void> {
      let current: string;
      try {
        current = await readToken();
      } catch {
        // No token file yet: the daemon has never run. Keep asking until it has.
        setConnection('down');
        timer = setTimeout(connect, RETRY_MS);
        return;
      }
      if (stopped) {
        return;
      }
      setToken(current);
      socket = new WebSocket(socketUrl(current, '/events'));
      socket.onopen = () => setConnection('live');
      socket.onmessage = (msg) => {
        const event: DaemonEvent = JSON.parse(String(msg.data));
        setJobs((prev) => applyEvent(prev, event));
      };
      socket.onclose = () => {
        setConnection('down');
        if (!stopped) {
          timer = setTimeout(connect, RETRY_MS);
        }
      };
    }

    connect();
    return () => {
      stopped = true;
      if (timer) {
        clearTimeout(timer);
      }
      socket?.close();
    };
  }, []);

  return { connection, jobs, token };
}
