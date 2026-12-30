import { SELF, env, reset, runDurableObjectAlarm, runInDurableObject } from 'cloudflare:test';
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

  it('keeps the start and the end of a log too big to keep whole', async () => {
    const { laptop, mini, id } = await running();
    const mb = (c: string) => `${c.repeat(1024 * 1024 - 1)}\n`;
    await call(`/v1/runner/jobs/${id}/log`, { token: mini, text: '==> Exporting\n' });
    for (const c of 'abcdefghijkl') {
      // As a Runner does: the test lease is short, and twelve 1 MB sends can outlast it on CI.
      await call(`/v1/runner/jobs/${id}/renew`, { method: 'POST', token: mini });
      const r = await call(`/v1/runner/jobs/${id}/log`, { token: mini, text: mb(c) });
      expect(r.status, `log ${c}: ${await r.clone().text()}`).toBe(200);
    }
    const last = await call(`/v1/runner/jobs/${id}/log`, { token: mini, text: '** ARCHIVE FAILED **\n' });
    expect(last.status, await last.clone().text()).toBe(200);
    const log = await (await call(`/v1/jobs/${id}/log`, { token: laptop })).text();
    expect(log.length).toBeLessThanOrEqual(8 * 1024 * 1024);
    expect(log.startsWith('==> Exporting\na')).toBe(true);
    expect(log.endsWith('l\n** ARCHIVE FAILED **\n')).toBe(true);
    expect(log.split('the middle of this log was cut').length).toBe(2); // one mark, however many cuts
    expect(log).not.toContain('d'.repeat(10)); // the middle went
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

describe('parcels: keys sent from one Mac to another, encrypted for the recipient', () => {
  // A valid age post-quantum recipient (age's own test key); the queue never decrypts, so any will do.
  const KEY = 'age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef6caq5aapdmwjjqpjfdyxnzr2zampc3uxy0dg4z2n2gm9su72p0pc3u0jvev55l694v78snxg3yzvcl7yda0eyytqj6a0ec477lnhcy5hzpz4zq3pxanve4cn62gqj3pjy5lqj9c6kyj4v2z8alktn8zh99970x79gjkv7522hv9kfz35zsnxhsx8wwtmu9cy3ftzjgwcp4sshn3llnylnpdsyz5jm72vefv4x5vfwytrefxg4wq3mv42wcrvkj742479zrxzpvp2p3e9fed9f0739vcu80r7ma28qfhnvlv4gfzel9q654dj3zmuvvz893azhxdvs9fxd0r7jzchzcfcs5mkyyjxhw0n2z6dvp9yn9qfdp29h0azxqyjw6v7fhyuzj7zel0uq6j9rd7wgrpz7mf5dnj43jwsgvrc8qcnhy7tu6dkdujuxzkp9xj43xe8h92ktre2a3u3s8mm5mrp9nr9pwkgtz4mdlq9hgn4fps4k57ff6wddn2fy23t47sm20r8km8sd2pcyyafnet8f0dajsrlyjeah4n3mssr6aseevuuskdvq5lzguyvpgwpta742c6698vgutzqgny8usfg0w2he7kq5vyxjd0f9hqg8xk26y9e4th0gezq92q4cpp5p2y9hf5f2cje5l0c3sa3a2qxmm38pxxvhxh99yzmfz0zk7r2s64nnwjhkfgfr3gf8xnmppcgmaykvh5sh6g7vk9790rf8ws0axmr2t7z8aae5fq2029uvcn2ghgt4fu4wgwdc0k0cz52qkvwmuzj8p8k5jgf3xzk5zmrkavjekjrpeq408xz3zxazwkc6tyfmhayrkfpjhwtz5mp8j8guqe43k2q6m2kte03vrw27y3wmqyu5etmt9dnkwcnnpmu9gz9dekfhdevf42ucshphnrk38ra6hx8w5f8q5ru0xdhrjxmwqf6cused7zc5xvq43r0zscjglpwlptpwydhqw64xz7ptjdyeyzpq2zkxtmzg29gzjpvzva4d3l0cenn9xs297wf4y4ukwrunf57xj6pm7nvrkwvtrt8hwcmgv8x7ajw7258ugf9wvkmk4052ekg87tw5vnx8nq2swyzv77v8yqlwsenvamr0zssknwts8rrhfuwj7ykysnq9jxy0uv3kuyt22djszjdtvpz6d0s0kwh8ryynddzud92emeyvvyqktd0jtj7rvvg5gch25v8smlvny3kvn5gagyz475ze2y6q466xqmz2n3hs77lddeqyta2nch5k2u5yacuk9ywnwfdzvyejnucz724hj77hrrmakm7pr3kxsrxq22ejexlud9fy2kdqmkg5yncz7jm5wv2qjk5w5kvcpqsry2yqffh2la52dxfjkjq5rzhjzeyn6dupn0qwtyv7s4lwg3xdarsdlwe2y3tujy480y7z39q259fzx6jhd2j0f5hagqpcpees7hzc2yrk5cy788uk3s7qvp5cpepx24gvws3m2g433exgwppnkjscec8qu4y9z9r7vccexjcjaen42245lmgmxmuavg9alej92322gvvyy2t6267v09ch64y0m53jff0vjj96s0ypk60hr3jw4myd6m5hpn3xjstx7tl2szhpr5qe8jj08ydjc4wy2rch2fhuy3pdfjax5awe9j99ly5hkntzz9fe5zatgjvzdd0kgtxs25njnajyf6ssekp7gelxquusn4pt25czh3scj68kq79wdn5tgm6yvm9nzavrg043x3msnygf8dweknw5jmqd0uvny6ttsn09508k0c55zfnegrm9efhxpfqdkmhh6gjtqmwze9pyyzk3tlhl53k2ykx3qheyty7saeq0d3fzv49zc0k';

  async function joinWithKey(laptop: string, name: string, pubkey: string | undefined) {
    const j = await json<{ code: string; poll: string }>(await call('/v1/join', { json: { name, kind: 'runner', pubkey } }));
    const approved = await json<{ pubkey: string | null }>(await call('/v1/approve', { token: laptop, json: { code: j.code } }));
    const done = await json<{ token: string }>(await call(`/v1/join/${j.poll}`));
    return { approved, token: done.token };
  }

  it('refuses a key that is not an age recipient', async () => {
    await setUp();
    const res = await call('/v1/join', { json: { name: 'mini', kind: 'runner', pubkey: 'ssh-ed25519 AAAA' } });
    expect(res.status).toBe(400);
  });

  it("approving hands back the joining Mac's own key, the one to encrypt to", async () => {
    const { laptop } = await setUp();
    const { approved } = await joinWithKey(laptop, 'mini', KEY);
    expect(approved.pubkey).toBe(KEY);
  });

  it('lists each runner with its key, so keys can be sent after approval too', async () => {
    const { laptop } = await setUp();
    await joinWithKey(laptop, 'mini', KEY);
    await joinWithKey(laptop, 'old', undefined);
    const runners = await json<{ name: string; pubkey: string | null }[]>(await call('/v1/runners', { token: laptop }));
    const added = runners.filter((r) => r.name !== 'laptop');
    expect(added.map((r) => [r.name, r.pubkey])).toEqual([
      ['mini', KEY],
      ['old', null],
    ]);
  });

  it('delivers a parcel once, to its recipient only', async () => {
    const { laptop, join } = await setUp();
    const { token: mini } = await joinWithKey(laptop, 'mini', KEY);
    const other = await join('other', 'runner');
    const sent = await call('/v1/devices/mini/parcels', { token: laptop, json: { app: 'github.com/a/b', data: 'YWdlLWVuY3J5cHRlZA==' } });
    expect(sent.status).toBe(201);
    expect(await json(await call('/v1/parcels', { token: other }))).toEqual([]);
    const got = await json<Array<{ app: string; data: string; sender: string }>>(await call('/v1/parcels', { token: mini }));
    expect(got).toHaveLength(1);
    expect(got[0]).toMatchObject({ app: 'github.com/a/b', data: 'YWdlLWVuY3J5cHRlZA==', sender: 'laptop' });
    expect(await json(await call('/v1/parcels', { token: mini }))).toEqual([]);
  });

  it('sends nothing to a Mac that has no key, or that does not exist', async () => {
    const { laptop, join } = await setUp();
    await join('keyless', 'runner');
    expect((await call('/v1/devices/keyless/parcels', { token: laptop, json: { data: 'eA==' } })).status).toBe(409);
    expect((await call('/v1/devices/nobody/parcels', { token: laptop, json: { data: 'eA==' } })).status).toBe(404);
    expect((await call('/v1/devices/keyless/parcels', { json: { data: 'eA==' } })).status).toBe(401);
  });

  it('drops an uncollected parcel after it expires, and a removed Mac’s parcels at once', async () => {
    const { laptop } = await setUp();
    const { token: mini } = await joinWithKey(laptop, 'mini', KEY);
    await call('/v1/devices/mini/parcels', { token: laptop, json: { data: 'eA==' } });
    await runInDurableObject(env.QUEUE.getByName('queue'), async (_q, state) => {
      state.storage.sql.exec('UPDATE parcels SET expires = 0');
    });
    await runDurableObjectAlarm(env.QUEUE.getByName('queue'));
    expect(await json(await call('/v1/parcels', { token: mini }))).toEqual([]);

    await call('/v1/devices/mini/parcels', { token: laptop, json: { data: 'eA==' } });
    await call('/v1/devices/mini', { method: 'DELETE', token: laptop });
    await runInDurableObject(env.QUEUE.getByName('queue'), async (_q, state) => {
      expect(state.storage.sql.exec('SELECT COUNT(*) AS n FROM parcels').one().n).toBe(0);
    });
  });
});

describe('asking a runner to update now', () => {
  async function reportCaps(token: string): Promise<{ update: boolean }> {
    return json<{ update: boolean }>(
      await call('/v1/runner/caps', { method: 'PUT', token, json: { caps: [], slots: {}, version: '0.3.6' } }),
    );
  }

  it('hands the request to the runner once, in its next capabilities report', async () => {
    const { laptop, join } = await setUp();
    const mini = await join('mini', 'runner');
    expect((await reportCaps(mini)).update).toBe(false);
    expect((await call('/v1/devices/mini/update', { token: laptop, json: {} })).status).toBe(200);
    expect((await reportCaps(mini)).update).toBe(true);
    expect((await reportCaps(mini)).update).toBe(false);
  });

  it('refuses a Mac that is not there, or that does not take builds', async () => {
    const { laptop, join } = await setUp();
    await join('watcher', 'client');
    expect((await call('/v1/devices/nobody/update', { token: laptop, json: {} })).status).toBe(404);
    expect((await call('/v1/devices/watcher/update', { token: laptop, json: {} })).status).toBe(409);
  });

  it('needs a device token to ask', async () => {
    const { join } = await setUp();
    await join('mini', 'runner');
    expect((await call('/v1/devices/mini/update', { json: {} })).status).toBe(401);
  });
});
