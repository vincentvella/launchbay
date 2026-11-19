import { useEffect, useState } from 'react';

import { socketUrl } from './api';
import type { LogEvent } from './api';

/** xcodebuild logs run to megabytes; a Text that size stalls layout, so only the tail is kept. */
const MAX_CHARS = 200_000;

export interface LogState {
  text: string;
  trimmed: boolean;
}

/** Tagged with the socket that filled it, so a replay after reconnecting never appends to stale text. */
interface TaggedLog extends LogState {
  jobId: number | null;
  socket: WebSocket | null;
}

const EMPTY: LogState = { text: '', trimmed: false };

function append(prev: TaggedLog, socket: WebSocket, jobId: number, data: string): TaggedLog {
  const same = prev.socket === socket;
  const next = (same ? prev.text : '') + data;
  if (next.length <= MAX_CHARS) {
    return { jobId, socket, text: next, trimmed: same && prev.trimmed };
  }
  return { jobId, socket, text: next.slice(-MAX_CHARS), trimmed: true };
}

/** A job's log, streamed from the start and live while the job runs. */
export function useLog(token: string | null, jobId: number | null): LogState {
  const [log, setLog] = useState<TaggedLog>({ ...EMPTY, jobId: null, socket: null });

  useEffect(() => {
    if (!token || jobId === null) {
      return;
    }
    const socket = new WebSocket(socketUrl(token, `/jobs/${jobId}/log/ws`));
    socket.onmessage = (msg) => {
      const event: LogEvent = JSON.parse(String(msg.data));
      if (event.type === 'log') {
        setLog((prev) => append(prev, socket, jobId, event.data));
      }
    };
    return () => socket.close();
  }, [token, jobId]);

  return log.jobId === jobId ? { text: log.text, trimmed: log.trimmed } : EMPTY;
}
