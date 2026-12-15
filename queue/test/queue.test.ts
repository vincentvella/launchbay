import { SELF, env, reset, runDurableObjectAlarm } from 'cloudflare:test';
import { afterEach, describe, expect, it } from 'vitest';

// Each test starts from an empty queue.
afterEach(async () => {
  await reset();
});

const BASE = 'https://queue.test';

async function call(path: string, init: { method?: string; token?: string; json?: unknown; text?: string } = {}) {
  const headers: Record<string, string> = {};
  if (init.token) headers.authorization = `Bearer ${init.token}`;
  let body: string | undefined;
  if (init.json !== undefined) {
    headers['content-type'] = 'application/json';
    body = JSON.stringify(init.json);
  } else if (init.text !== undefined) {
    body = init.text;
  }
  return SELF.fetch(`${BASE}${path}`, { method: init.method ?? (body ? 'POST' : 'GET'), headers, body });
}

async function json<T = Record<string, unknown>>(res: Response): Promise<T> {
  return (await res.json()) as T;
}

/** The first device, then a second Mac that joins and is approved by it. */
async function setUp() {
  const first = await json<{ token: string }>(
    await call('/v1/setup', { token: 'setup-secret', json: { name: 'laptop', kind: 'runner' } }),
  );
  const join = async (name: string, kind: string) => {
    const j = await json<{ code: string; poll: string }>(await call('/v1/join', { json: { name, kind } }));
    expect((await call('/v1/approve', { token: first.token, json: { code: j.code } })).status).toBe(200);
    const done = await json<{ status: string; token: string }>(await call(`/v1/join/${j.poll}`));
    expect(done.status).toBe('approved');
    return done.token;
  };
  return { laptop: first.token, join };
}

async function caps(token: string, list: string[], slots: Record<string, number>) {
  const res = await call('/v1/runner/caps', { method: 'PUT', token, json: { caps: list, slots, version: '0.3.0' } });
  expect(res.status).toBe(200);
}

async function queue(token: string, platform: string, needCaps: string[] = [], pin?: string) {
  const res = await call('/v1/jobs', { token, json: { spec: { argv: ['run-build', platform] }, needs: { platform, caps: needCaps }, pin } });
  expect(res.status).toBe(201);
  return json<{ id: number; status: string }>(res);
}

async function claim(token: string) {
  const res = await call('/v1/runner/claim', { method: 'POST', token });
  return res.status === 204 ? null : json<{ id: number; runner: string; leaseMs: number }>(res);
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

describe('devices', () => {
  it('lets the first device in only with the setup token, and only once', async () => {
    expect((await call('/v1/setup', { token: 'wrong', json: { name: 'a', kind: 'runner' } })).status).toBe(401);
    expect((await call('/v1/setup', { token: 'setup-secret', json: { name: 'a', kind: 'runner' } })).status).toBe(200);
    expect((await call('/v1/setup', { token: 'setup-secret', json: { name: 'b', kind: 'runner' } })).status).toBe(409);
  });

  it('joins a Mac by a code approved from a joined one, and hands its token out once', async () => {
    const { laptop } = await setUp();
    const j = await json<{ code: string; poll: string }>(await call('/v1/join', { json: { name: 'mini', kind: 'runner' } }));
    expect(j.code).toMatch(/^[A-Z2-9]{4}-[A-Z2-9]{4}$/);
    expect(await json(await call(`/v1/join/${j.poll}`))).toEqual({ status: 'pending' });
    // Not without a token, and not with a wrong code.
    expect((await call('/v1/approve', { json: { code: j.code } })).status).toBe(401);
    expect((await call('/v1/approve', { token: laptop, json: { code: 'AAAA-AAAA' } })).status).toBe(404);
    expect((await call('/v1/approve', { token: laptop, json: { code: j.code.toLowerCase() } })).status).toBe(200);
    const done = await json<{ token: string; name: string }>(await call(`/v1/join/${j.poll}`));
    expect(done.name).toBe('mini');
    expect((await call(`/v1/join/${j.poll}`)).status).toBe(404);
    expect((await call('/v1/runners', { token: done.token })).status).toBe(200);
  });

  it('lists Macs waiting to join, with their codes, to joined Macs only', async () => {
    const { laptop } = await setUp();
    const j = await json<{ code: string; poll: string }>(await call('/v1/join', { json: { name: 'mini', kind: 'runner' } }));
    expect((await call('/v1/joins')).status).toBe(401);
    expect(await json(await call('/v1/joins', { token: laptop }))).toMatchObject([{ name: 'mini', kind: 'runner', code: j.code }]);
    await call('/v1/approve', { token: laptop, json: { code: j.code } });
    expect(await json(await call('/v1/joins', { token: laptop }))).toEqual([]);
  });

  it('keeps the apps Macs build, once each', async () => {
    const { laptop } = await setUp();
    await call('/v1/apps', { method: 'PUT', token: laptop, json: { keys: ['github.com/a/b', 'github.com/a/c'] } });
    const res = await call('/v1/apps', { method: 'PUT', token: laptop, json: { keys: ['github.com/a/b'] } });
    expect(await json(res)).toEqual(['github.com/a/b', 'github.com/a/c']);
    expect((await call('/v1/apps')).status).toBe(401);
  });

  it('refuses taken names, and a revoked token', async () => {
    const { laptop, join } = await setUp();
    expect((await call('/v1/join', { json: { name: 'laptop', kind: 'runner' } })).status).toBe(409);
    const mini = await join('mini', 'runner');
    expect((await call('/v1/devices/mini', { method: 'DELETE', token: laptop })).status).toBe(200);
    expect((await call('/v1/runners', { token: mini })).status).toBe(401);
  });

  it('keeps clients off the runner endpoints', async () => {
    const { join } = await setUp();
    const phone = await join('phone', 'client');
    expect((await call('/v1/runner/claim', { method: 'POST', token: phone })).status).toBe(403);
    expect((await queue(phone, 'ios')).status).toBe('queued');
  });
});

describe('matching', () => {
  it('offers a job only to a Mac with every need, a free slot, and the pin', async () => {
    const { laptop, join } = await setUp();
    const mini = await join('mini', 'runner');
    await caps(laptop, ['eas'], { ios: 1, android: 1 });
    await caps(mini, ['eas', 'sign:ios:coffee.caliburr.app:app-store'], { ios: 1, android: 0 });

    const signed = await queue(laptop, 'ios', ['sign:ios:coffee.caliburr.app:app-store']);
    expect(await claim(laptop)).toBeNull(); // can't sign it
    expect((await claim(mini))?.id).toBe(signed.id);

    const ios = await queue(laptop, 'ios', ['eas']);
    expect(await claim(mini)).toBeNull(); // its one iOS slot is busy
    const pinned = await queue(laptop, 'android', [], 'mini');
    expect(await claim(mini)).toBeNull(); // pinned to it, but it has no Android slots
    expect((await claim(laptop))?.id).toBe(ios.id); // oldest it can take; the pinned one isn't its
    expect(await claim(laptop)).toBeNull();
    expect((await json<{ status: string }>(await call(`/v1/jobs/${pinned.id}`, { token: laptop }))).status).toBe('queued');
  });

  it('gives a job to exactly one of two Macs that race for it', async () => {
    const { laptop, join } = await setUp();
    const mini = await join('mini', 'runner');
    await caps(laptop, [], { android: 1 });
    await caps(mini, [], { android: 1 });
    const job = await queue(laptop, 'android');
    const results = await Promise.all([claim(laptop), claim(mini), claim(laptop), claim(mini)]);
    const won = results.filter((r) => r !== null);
    expect(won).toHaveLength(1);
    expect(won[0]?.id).toBe(job.id);
  });
});

describe('a running job', () => {
  async function running() {
    const { laptop, join } = await setUp();
    const mini = await join('mini', 'runner');
    await caps(mini, [], { android: 1 });
    const job = await queue(laptop, 'android');
    expect((await claim(mini))?.id).toBe(job.id);
    return { laptop, mini, id: job.id };
  }

  it('streams its log and finishes with an artifact', async () => {
    const { laptop, mini, id } = await running();
    await call(`/v1/runner/jobs/${id}/log`, { token: mini, text: '==> Installing\n' });
    await call(`/v1/runner/jobs/${id}/log`, { token: mini, text: '==> Building\n' });
    const all = await call(`/v1/jobs/${id}/log`, { token: laptop });
    expect(await all.text()).toBe('==> Installing\n==> Building\n');
    expect(all.headers.get('x-next')).toBe('2');
    const tail = await call(`/v1/jobs/${id}/log?after=1`, { token: laptop });
    expect(await tail.text()).toBe('==> Building\n');

    const artifact = { name: 'app-release.aab', size: 31052398, sha256: 'ab12' };
    const done = await json<{ status: string; artifact: unknown; runner: string }>(
      await call(`/v1/runner/jobs/${id}/finish`, { token: mini, json: { status: 'succeeded', artifact } }),
    );
    expect(done).toMatchObject({ status: 'succeeded', artifact, runner: 'mini' });
    // Finished: no more log, renewals or finishes.
    expect((await call(`/v1/runner/jobs/${id}/renew`, { method: 'POST', token: mini })).status).toBe(409);
  });

  it('only takes reports from the Mac that holds it', async () => {
    const { laptop, id } = await running();
    expect((await call(`/v1/runner/jobs/${id}/log`, { token: laptop, text: 'x' })).status).toBe(409);
    expect((await call(`/v1/runner/jobs/${id}/finish`, { token: laptop, json: { status: 'failed' } })).status).toBe(409);
  });

  it('fails when its Mac stops renewing the lease', async () => {
    const { laptop, mini, id } = await running();
    expect((await call(`/v1/runner/jobs/${id}/renew`, { method: 'POST', token: mini })).status).toBe(200);
    await sleep(300); // past the 200 ms test lease
    // The alarm usually fires on its own by now; run it in case it hasn't.
    await runDurableObjectAlarm(env.QUEUE.getByName('queue'));
    const j = await json<{ status: string; error: string }>(await call(`/v1/jobs/${id}`, { token: laptop }));
    expect(j).toMatchObject({ status: 'failed', error: 'mini stopped answering' });
    // The Mac wakes still building: told to stop.
    expect((await call(`/v1/runner/jobs/${id}/renew`, { method: 'POST', token: mini })).status).toBe(409);
  });

  it('is canceled through its runner, and a retry queues a fresh copy', async () => {
    const { laptop, mini, id } = await running();
    expect((await call(`/v1/jobs/${id}/cancel`, { method: 'POST', token: laptop })).status).toBe(200);
    expect(await json(await call(`/v1/runner/jobs/${id}/renew`, { method: 'POST', token: mini }))).toMatchObject({
      cancel: true,
    });
    await call(`/v1/runner/jobs/${id}/finish`, { token: mini, json: { status: 'canceled' } });
    const again = await json<{ id: number; status: string; retryOf: number }>(
      await call(`/v1/jobs/${id}/retry`, { method: 'POST', token: laptop }),
    );
    expect(again).toMatchObject({ status: 'queued', retryOf: id });
    expect(again.id).not.toBe(id);
  });

  it('cancels a queued job outright', async () => {
    const { laptop } = await setUp();
    const job = await queue(laptop, 'ios');
    const j = await json<{ status: string }>(await call(`/v1/jobs/${job.id}/cancel`, { method: 'POST', token: laptop }));
    expect(j.status).toBe('canceled');
  });
});

describe('runners', () => {
  it('lists each runner with what it can do and what it is running', async () => {
    const { laptop, join } = await setUp();
    const mini = await join('mini', 'runner');
    await caps(mini, ['eas'], { ios: 1 });
    const job = await queue(laptop, 'ios', ['eas']);
    await claim(mini);
    const list = await json<Array<{ name: string; online: boolean; caps: string[]; jobs: number[] }>>(
      await call('/v1/runners', { token: laptop }),
    );
    expect(list.find((r) => r.name === 'mini')).toMatchObject({ online: true, caps: ['eas'], jobs: [job.id] });
  });

  it('pushes a job to a connected runner over its WebSocket', async () => {
    const { laptop, join } = await setUp();
    const mini = await join('mini', 'runner');
    await caps(mini, [], { android: 1 });
    const res = await SELF.fetch(`${BASE}/v1/runner/ws`, {
      headers: { upgrade: 'websocket', authorization: `Bearer ${mini}` },
    });
    const ws = res.webSocket;
    expect(ws).toBeTruthy();
    ws!.accept();
    const got = new Promise<string>((resolve) => ws!.addEventListener('message', (e) => resolve(String(e.data))));
    await queue(laptop, 'android');
    expect(JSON.parse(await got)).toEqual({ type: 'job' });
    ws!.close();
  });
});
