import type { NewBuild } from './api';

type Event = [name: string, extra?: Record<string, boolean | string>];

/** What a request the daemon accepted counts as, if anything. Jobs queued with the CLI aren't counted. */
export function requestEvent(path: string, body: unknown): Event | null {
  const { platform } = (body ?? {}) as { platform: string };
  switch (path) {
    case '/builds': {
      const { release, simulator, submit } = body as NewBuild;
      return ['build queued', { platform, release, simulator, submit }];
    }
    case '/submits':
      return ['upload queued'];
    case '/promotes':
      return ['promote queued', { platform }];
    case '/listings/pull':
      return ['listing pulled', { platform }];
    case '/listings/push':
      return ['listing pushed', { platform }];
    case '/screenshots':
      return ['screenshots queued', { platform }];
    case '/queue/approve':
      return ['mac approved'];
    default:
      return null;
  }
}
