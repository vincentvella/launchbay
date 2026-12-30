// Launchbay's shared queue: every Mac dials out to it, nothing dials in to a Mac. It holds job
// descriptions, leases, which Mac can do what, and logs; never signing material, store
// credentials or secrets. One Durable Object is the whole queue (one owner, their Macs), so every
// change to a job happens in one place and two Macs can never claim the same job.
import { DurableObject } from 'cloudflare:workers';

export interface Env {
  QUEUE: DurableObjectNamespace<Queue>;
  /** Set once by `launchbay queue setup`; lets the first device in while there are none. */
  SETUP_TOKEN?: string;
  /** How long a claim holds without a renewal. */
  LEASE_MS?: string;
}

type Kind = 'client' | 'runner';
type Status = 'queued' | 'running' | 'succeeded' | 'failed' | 'canceled';

interface Device {
  name: string;
  kind: Kind;
  caps: string[];
  slots: Record<string, number>;
  version: string | null;
  lastSeen: number | null;
}

interface Needs {
  platform: string;
  caps: string[];
}

interface Job {
  id: number;
  spec: unknown;
  needs: Needs;
  pin: string | null;
  status: Status;
  runner: string | null;
  cancel: boolean;
  error: string | null;
  artifact: unknown;
  created: number;
  started: number | null;
  finished: number | null;
  retryOf: number | null;
}

type JobRow = {
  id: number;
  spec: string;
  needs: string;
  pin: string | null;
  status: Status;
  runner: string | null;
  lease_until: number | null;
  cancel: number;
  error: string | null;
  artifact: string | null;
  created: number;
  started: number | null;
  finished: number | null;
  retry_of: number | null;
};

type DeviceRow = {
  name: string;
  kind: Kind;
  caps: string;
  slots: string;
  version: string | null;
  last_seen: number | null;
};

/** A runner seen within this long is online. */
const ONLINE_MS = 60_000;
const JOIN_MS = 10 * 60_000;
/** Per job; a build that prints more has its log cut there. */
const MAX_LOG_BYTES = 8 * 1024 * 1024;
/** Kept from the start of a log that outgrows MAX_LOG_BYTES; the rest of the room keeps its end. */
const LOG_HEAD_BYTES = 2 * 1024 * 1024;
/** Stands where a log's middle was dropped; a row of its own, so later cuts find it. */
const LOG_CUT_MARK = '\n[… the middle of this log was cut to keep it under 8 MB; the start and the latest part are kept …]\n';

const encoder = new TextEncoder();
/** A string's size in UTF-8, as the log's limits count it. */
function bytes(text: string): number {
  return encoder.encode(text).length;
}
const NAME = /^[a-z0-9][a-z0-9-]{0,39}$/;
/** An age post-quantum recipient (ML-KEM-768 with X25519): the public half of a key that never leaves its Mac. */
const PUBKEY = /^age1pq1[02-9ac-hj-np-z]{1000,3000}$/;
/** How long an uncollected parcel waits, and how big one may be (an app's keys are kilobytes). */
const PARCEL_MS = 10 * 60_000;
const MAX_PARCEL = 4 * 1024 * 1024;

class HttpError extends Error {
  public constructor(
    public readonly status: number,
    message: string,
  ) {
    super(message);
  }
}

function toJob(r: JobRow): Job {
  return {
    id: r.id,
    spec: JSON.parse(r.spec),
    needs: JSON.parse(r.needs),
    pin: r.pin,
    status: r.status,
    runner: r.runner,
    cancel: r.cancel === 1,
    error: r.error,
    artifact: r.artifact ? JSON.parse(r.artifact) : null,
    created: r.created,
    started: r.started,
    finished: r.finished,
    retryOf: r.retry_of,
  };
}

function toDevice(r: DeviceRow): Device {
  return {
    name: r.name,
    kind: r.kind,
    caps: JSON.parse(r.caps),
    slots: JSON.parse(r.slots),
    version: r.version,
    lastSeen: r.last_seen,
  };
}

function randomToken(bytes: number): string {
  const b = crypto.getRandomValues(new Uint8Array(bytes));
  return btoa(String.fromCharCode(...b)).replaceAll('+', '-').replaceAll('/', '_').replaceAll('=', '');
}

async function sha256(text: string): Promise<string> {
  const d = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text));
  return [...new Uint8Array(d)].map((x) => x.toString(16).padStart(2, '0')).join('');
}

/** Short, unambiguous, typed from one Mac's screen into another's terminal. */
function joinCode(): string {
  const alphabet = 'ABCDEFGHJKMNPQRSTUVWXYZ23456789';
  const b = crypto.getRandomValues(new Uint8Array(8));
  const c = [...b].map((x) => alphabet[x % alphabet.length]).join('');
  return `${c.slice(0, 4)}-${c.slice(4)}`;
}

function bearer(req: Request): string | null {
  const h = req.headers.get('authorization') ?? '';
  return h.startsWith('Bearer ') ? h.slice(7) : null;
}

async function body<T>(req: Request): Promise<T> {
  try {
    return (await req.json()) as T;
  } catch {
    throw new HttpError(400, 'the body must be JSON');
  }
}

function stringList(v: unknown, what: string): string[] {
  if (!Array.isArray(v) || !v.every((x) => typeof x === 'string')) {
    throw new HttpError(400, `${what} must be a list of strings`);
  }
  return v;
}

export class Queue extends DurableObject<Env> {
  public constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    ctx.blockConcurrencyWhile(async () => {
      this.ctx.storage.sql.exec(`
        CREATE TABLE IF NOT EXISTS devices (
          name TEXT PRIMARY KEY, kind TEXT NOT NULL, token_hash TEXT NOT NULL UNIQUE,
          caps TEXT NOT NULL DEFAULT '[]', slots TEXT NOT NULL DEFAULT '{}',
          version TEXT, last_seen INTEGER, created INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS joins (
          code TEXT PRIMARY KEY, poll TEXT NOT NULL UNIQUE, name TEXT NOT NULL, kind TEXT NOT NULL,
          token TEXT, expires INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS jobs (
          id INTEGER PRIMARY KEY AUTOINCREMENT, spec TEXT NOT NULL, needs TEXT NOT NULL, pin TEXT,
          status TEXT NOT NULL, runner TEXT, lease_until INTEGER, cancel INTEGER NOT NULL DEFAULT 0,
          error TEXT, artifact TEXT, created INTEGER NOT NULL, started INTEGER, finished INTEGER,
          retry_of INTEGER);
        CREATE INDEX IF NOT EXISTS jobs_status ON jobs (status, id);
        CREATE TABLE IF NOT EXISTS apps (key TEXT PRIMARY KEY, added INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS parcels (
          id INTEGER PRIMARY KEY AUTOINCREMENT, device TEXT NOT NULL, sender TEXT NOT NULL,
          app TEXT, data TEXT NOT NULL, created INTEGER NOT NULL, expires INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS logs (
          job_id INTEGER NOT NULL, seq INTEGER NOT NULL, text TEXT NOT NULL,
          PRIMARY KEY (job_id, seq));
      `);
      // Added after the first deploy: each Mac's public key, sent with its join.
      for (const table of ['devices', 'joins']) {
        const cols = this.ctx.storage.sql.exec<{ name: string }>(`PRAGMA table_info(${table})`).toArray();
        if (!cols.some((c) => c.name === 'pubkey')) {
          this.ctx.storage.sql.exec(`ALTER TABLE ${table} ADD COLUMN pubkey TEXT`);
        }
      }
      // A Mac asked, from another, to look for a newer Launchbay now rather than at its next
      // six-hourly check. Handed back once, in its next capabilities report.
      const deviceCols = this.ctx.storage.sql.exec<{ name: string }>('PRAGMA table_info(devices)').toArray();
      if (!deviceCols.some((c) => c.name === 'update_requested')) {
        this.ctx.storage.sql.exec('ALTER TABLE devices ADD COLUMN update_requested INTEGER NOT NULL DEFAULT 0');
      }
    });
  }

  private get leaseMs(): number {
    return Number(this.env.LEASE_MS ?? '60000');
  }

  private sql<T extends Record<string, SqlStorageValue>>(query: string, ...args: SqlStorageValue[]): T[] {
    return this.ctx.storage.sql.exec<T>(query, ...args).toArray();
  }

  public async fetch(req: Request): Promise<Response> {
    try {
      return await this.route(req);
    } catch (e) {
      if (e instanceof HttpError) {
        return Response.json({ error: e.message }, { status: e.status });
      }
      throw e;
    }
  }

  private async route(req: Request): Promise<Response> {
    const url = new URL(req.url);
    const parts = url.pathname.split('/').filter(Boolean);
    if (parts[0] !== 'v1') {
      throw new HttpError(404, 'not found');
    }
    const [, a, b, c] = parts;
    const m = req.method;

    // Unauthenticated: only what a Mac without a token needs to get one.
    if (m === 'POST' && a === 'setup' && !b) return this.setup(req);
    if (m === 'POST' && a === 'join' && !b) return this.join(req);
    if (m === 'GET' && a === 'join' && b && !c) return this.joinStatus(b);

    const me = await this.authenticate(req);
    if (m === 'POST' && a === 'approve' && !b) return this.approve(req);
    if (m === 'GET' && a === 'joins' && !b) return this.pendingJoins();
    if (m === 'GET' && a === 'apps' && !b) return this.apps();
    if (m === 'PUT' && a === 'apps' && !b) return this.addApps(req);
    if (m === 'POST' && a === 'devices' && b && c === 'parcels') return this.sendParcel(req, me, b);
    if (m === 'GET' && a === 'parcels' && !b) return this.collectParcels(me);
    if (m === 'GET' && a === 'runners' && !b) return this.runners();
    if (m === 'DELETE' && a === 'devices' && b && !c) return this.revoke(b);
    if (m === 'POST' && a === 'devices' && b && c === 'update') return this.requestUpdate(b);
    if (a === 'jobs') {
      if (m === 'POST' && !b) return this.queue(req);
      if (m === 'GET' && !b) return this.list(url);
      const id = Number(b);
      if (!Number.isInteger(id)) throw new HttpError(404, 'not found');
      if (m === 'GET' && !c) return Response.json(this.job(id));
      if (m === 'GET' && c === 'log') return this.readLog(id, url);
      if (m === 'POST' && c === 'cancel') return this.cancel(id);
      if (m === 'POST' && c === 'retry') return this.retry(id);
    }
    if (a === 'runner') {
      if (me.kind !== 'runner') throw new HttpError(403, 'this device is a client, not a runner');
      if (m === 'GET' && b === 'ws' && !c) return this.socket(req, me);
      if (m === 'PUT' && b === 'caps' && !c) return this.setCaps(req, me);
      if (m === 'POST' && b === 'claim' && !c) return this.claim(me);
      if (b === 'jobs' && c) {
        const id = Number(c);
        const action = parts[4];
        if (m === 'POST' && action === 'renew') return this.renew(id, me);
        if (m === 'POST' && action === 'log') return this.appendLog(id, me, req);
        if (m === 'POST' && action === 'finish') return this.finish(id, me, req);
      }
    }
    throw new HttpError(404, 'not found');
  }

  // ---- devices ----

  private async authenticate(req: Request): Promise<Device> {
    const token = bearer(req);
    if (!token) throw new HttpError(401, 'no token');
    const rows = this.sql<DeviceRow>(
      'SELECT name, kind, caps, slots, version, last_seen FROM devices WHERE token_hash = ?',
      await sha256(token),
    );
    if (!rows.length) throw new HttpError(401, 'unknown or revoked token');
    this.ctx.storage.sql.exec('UPDATE devices SET last_seen = ? WHERE name = ?', Date.now(), rows[0].name);
    return toDevice(rows[0]);
  }

  private async addDevice(name: string, kind: Kind): Promise<string> {
    const token = `lbq_${randomToken(32)}`;
    this.ctx.storage.sql.exec(
      'INSERT INTO devices (name, kind, token_hash, created) VALUES (?, ?, ?, ?)',
      name,
      kind,
      await sha256(token),
      Date.now(),
    );
    return token;
  }

  private checkName(name: unknown, kind: unknown): { name: string; kind: Kind } {
    if (typeof name !== 'string' || !NAME.test(name)) {
      throw new HttpError(400, 'name: lowercase letters, digits and -, up to 40');
    }
    if (kind !== 'client' && kind !== 'runner') {
      throw new HttpError(400, 'kind is client or runner');
    }
    if (this.sql('SELECT 1 FROM devices WHERE name = ?', name).length) {
      throw new HttpError(409, `there's already a device named ${name}`);
    }
    return { name, kind };
  }

  /** The first device, with the setup token, while there are none. */
  private async setup(req: Request): Promise<Response> {
    const expected = this.env.SETUP_TOKEN;
    if (!expected || bearer(req) !== expected) throw new HttpError(401, 'wrong setup token');
    if (this.sql('SELECT 1 FROM devices').length) {
      throw new HttpError(409, 'already set up; join from a new Mac and approve it from this one');
    }
    const b = await body<{ name?: unknown; kind?: unknown }>(req);
    const { name, kind } = this.checkName(b.name, b.kind ?? 'runner');
    return Response.json({ name, kind, token: await this.addDevice(name, kind) });
  }

  /** A new Mac asks in: it shows `code` to type on a joined Mac, and polls with `poll`. */
  private async join(req: Request): Promise<Response> {
    const b = await body<{ name?: unknown; kind?: unknown; pubkey?: unknown }>(req);
    const { name, kind } = this.checkName(b.name, b.kind);
    const pubkey = b.pubkey ?? null;
    if (pubkey !== null && (typeof pubkey !== 'string' || !PUBKEY.test(pubkey))) {
      throw new HttpError(400, 'pubkey must be an age post-quantum recipient (age1pq1...)');
    }
    this.ctx.storage.sql.exec('DELETE FROM joins WHERE expires < ?', Date.now());
    if (this.sql('SELECT 1 FROM joins').length >= 5) throw new HttpError(429, 'too many joins waiting');
    if (this.sql('SELECT 1 FROM joins WHERE name = ?', name).length) {
      throw new HttpError(409, `a join for ${name} is already waiting`);
    }
    const code = joinCode();
    const poll = randomToken(24);
    const expires = Date.now() + JOIN_MS;
    this.ctx.storage.sql.exec(
      'INSERT INTO joins (code, poll, name, kind, expires, pubkey) VALUES (?, ?, ?, ?, ?, ?)',
      code,
      poll,
      name,
      kind,
      expires,
      pubkey,
    );
    await this.schedule();
    return Response.json({ code, poll, expires });
  }

  /** Pending until approved; then the token, once. */
  private joinStatus(poll: string): Response {
    const rows = this.sql<{ name: string; kind: string; token: string | null; expires: number }>(
      'SELECT name, kind, token, expires FROM joins WHERE poll = ?',
      poll,
    );
    const j = rows[0];
    if (!j || j.expires < Date.now()) throw new HttpError(404, 'no such join, or it expired');
    if (!j.token) return Response.json({ status: 'pending' });
    this.ctx.storage.sql.exec('DELETE FROM joins WHERE poll = ?', poll);
    return Response.json({ status: 'approved', name: j.name, kind: j.kind, token: j.token });
  }

  /** Macs waiting to be let in, with the code each shows, so a joined Mac can approve the one it expects. */
  private pendingJoins(): Response {
    return Response.json(
      this.sql<{ name: string; kind: string; code: string; expires: number }>(
        'SELECT name, kind, code, expires FROM joins WHERE token IS NULL AND expires > ? ORDER BY expires',
        Date.now(),
      ),
    );
  }

  /** Apps some Mac on the queue builds or queues (git remote + subfolder), so a new Mac can find its checkouts. */
  private apps(): Response {
    return Response.json(this.sql<{ key: string }>('SELECT key FROM apps ORDER BY key').map((r) => r.key));
  }

  private async addApps(req: Request): Promise<Response> {
    const b = await body<{ keys?: unknown }>(req);
    const keys = stringList(b.keys, 'keys');
    for (const k of keys) {
      this.ctx.storage.sql.exec('INSERT OR IGNORE INTO apps (key, added) VALUES (?, ?)', k, Date.now());
    }
    return this.apps();
  }

  private async approve(req: Request): Promise<Response> {
    const b = await body<{ code?: unknown }>(req);
    const code = typeof b.code === 'string' ? b.code.trim().toUpperCase() : '';
    const j = this.sql<{ name: string; kind: Kind; token: string | null; expires: number; pubkey: string | null }>(
      'SELECT name, kind, token, expires, pubkey FROM joins WHERE code = ?',
      code,
    )[0];
    if (!j || j.expires < Date.now() || j.token) throw new HttpError(404, 'no join waiting with that code');
    const { name, kind } = this.checkName(j.name, j.kind);
    const token = await this.addDevice(name, kind);
    // The key the joining Mac sent with this very code: what an approver may encrypt to.
    this.ctx.storage.sql.exec('UPDATE devices SET pubkey = ? WHERE name = ?', j.pubkey, name);
    this.ctx.storage.sql.exec('UPDATE joins SET token = ? WHERE code = ?', token, code);
    return Response.json({ name, kind, pubkey: j.pubkey });
  }

  /**
   * Ciphertext for one Mac, from another: an app's keys, encrypted on the sender for the
   * recipient's public key, which the queue can't read. Held until collected, at most 10 minutes.
   */
  private async sendParcel(req: Request, me: Device, to: string): Promise<Response> {
    const target = this.sql<{ pubkey: string | null }>('SELECT pubkey FROM devices WHERE name = ?', to)[0];
    if (!target) throw new HttpError(404, `no device named ${to}`);
    if (!target.pubkey) throw new HttpError(409, `${to} has no key to send to; it joined before keys existed`);
    const b = await body<{ data?: unknown; app?: unknown }>(req);
    if (typeof b.data !== 'string' || !b.data) throw new HttpError(400, 'data is the base64 ciphertext');
    if (b.data.length > MAX_PARCEL) throw new HttpError(413, 'parcel too big (4 MB at most)');
    const waiting = this.sql<{ n: number }>('SELECT COUNT(*) AS n FROM parcels WHERE device = ?', to)[0].n;
    if (waiting >= 20) throw new HttpError(429, `${to} has 20 parcels waiting already`);
    const id = this.sql<{ id: number }>(
      'INSERT INTO parcels (device, sender, app, data, created, expires) VALUES (?, ?, ?, ?, ?, ?) RETURNING id',
      to,
      me.name,
      typeof b.app === 'string' ? b.app : null,
      b.data,
      Date.now(),
      Date.now() + PARCEL_MS,
    )[0].id;
    await this.schedule();
    this.send(to, { type: 'parcel' });
    return Response.json({ id, to }, { status: 201 });
  }

  /** This Mac's parcels, handed over once: they're gone from the queue as they're returned. */
  private collectParcels(me: Device): Response {
    const rows = this.sql<{ id: number; sender: string; app: string | null; data: string; created: number }>(
      'SELECT id, sender, app, data, created FROM parcels WHERE device = ? AND expires > ? ORDER BY id',
      me.name,
      Date.now(),
    );
    this.ctx.storage.sql.exec('DELETE FROM parcels WHERE device = ?', me.name);
    return Response.json(rows);
  }

  private revoke(name: string): Response {
    const gone = this.ctx.storage.sql.exec('DELETE FROM devices WHERE name = ?', name).rowsWritten;
    this.ctx.storage.sql.exec('DELETE FROM parcels WHERE device = ?', name);
    if (!gone) throw new HttpError(404, `no device named ${name}`);
    for (const ws of this.ctx.getWebSockets(name)) ws.close(4001, 'revoked');
    return Response.json({ revoked: name });
  }

  private runners(): Response {
    const now = Date.now();
    // Each runner's public key, so a Mac on the queue can send it app keys after approval too.
    const rows = this.sql<DeviceRow & { pubkey: string | null }>(
      "SELECT name, kind, caps, slots, version, last_seen, pubkey FROM devices WHERE kind = 'runner' ORDER BY name",
    );
    const devices = rows.map((r) => ({ ...toDevice(r), pubkey: r.pubkey }));
    const running = this.sql<{ runner: string; id: number }>(
      "SELECT runner, id FROM jobs WHERE status = 'running'",
    );
    return Response.json(
      devices.map((d) => ({
        ...d,
        online: d.lastSeen !== null && now - d.lastSeen < ONLINE_MS,
        connected: this.ctx.getWebSockets(d.name).length > 0,
        jobs: running.filter((r) => r.runner === d.name).map((r) => r.id),
      })),
    );
  }

  private async setCaps(req: Request, me: Device): Promise<Response> {
    const b = await body<{ caps?: unknown; slots?: unknown; version?: unknown }>(req);
    const caps = stringList(b.caps, 'caps');
    const slots = b.slots;
    if (
      typeof slots !== 'object' ||
      slots === null ||
      !Object.values(slots).every((n) => Number.isInteger(n) && (n as number) >= 0)
    ) {
      throw new HttpError(400, 'slots maps a platform to how many builds of it this Mac runs at once');
    }
    const version = typeof b.version === 'string' ? b.version : null;
    this.ctx.storage.sql.exec(
      'UPDATE devices SET caps = ?, slots = ?, version = ? WHERE name = ?',
      JSON.stringify(caps),
      JSON.stringify(slots),
      version,
      me.name,
    );
    // Read and cleared with no await between, which a Durable Object runs without interleaving:
    // a request is acted on exactly once.
    const update =
      this.sql<{ update_requested: number }>('SELECT update_requested FROM devices WHERE name = ?', me.name)[0]
        ?.update_requested === 1;
    if (update) {
      this.ctx.storage.sql.exec('UPDATE devices SET update_requested = 0 WHERE name = ?', me.name);
    }
    this.offer();
    return Response.json({ name: me.name, caps, slots, version, update });
  }

  /**
   * Asks a runner to look for a newer Launchbay at its next capabilities report rather than its
   * next six-hourly check. All it can do is bring forward an update the runner would install
   * anyway: what it installs is checked (signed by the same Developer ID team, notarized).
   */
  private requestUpdate(name: string): Response {
    const target = this.sql<{ kind: string }>('SELECT kind FROM devices WHERE name = ?', name)[0];
    if (!target) throw new HttpError(404, `no device named ${name}`);
    if (target.kind !== 'runner') throw new HttpError(409, `${name} doesn't take builds, so it has no runner to update`);
    this.ctx.storage.sql.exec('UPDATE devices SET update_requested = 1 WHERE name = ?', name);
    return Response.json({ requested: name });
  }

  // ---- jobs ----

  private job(id: number): Job {
    const r = this.sql<JobRow>('SELECT * FROM jobs WHERE id = ?', id)[0];
    if (!r) throw new HttpError(404, `no job ${id}`);
    return toJob(r);
  }

  private async queue(req: Request): Promise<Response> {
    const b = await body<{ spec?: unknown; needs?: { platform?: unknown; caps?: unknown }; pin?: unknown }>(req);
    if (b.spec === undefined) throw new HttpError(400, 'spec is required');
    const platform = b.needs?.platform;
    if (typeof platform !== 'string' || !platform) throw new HttpError(400, 'needs.platform is required');
    const caps = stringList(b.needs?.caps ?? [], 'needs.caps');
    const pin = typeof b.pin === 'string' ? b.pin : null;
    const id = this.insertJob(b.spec, { platform, caps }, pin, null);
    this.offer();
    return Response.json(this.job(id), { status: 201 });
  }

  private insertJob(spec: unknown, needs: Needs, pin: string | null, retryOf: number | null): number {
    return this.sql<{ id: number }>(
      "INSERT INTO jobs (spec, needs, pin, status, created, retry_of) VALUES (?, ?, ?, 'queued', ?, ?) RETURNING id",
      JSON.stringify(spec),
      JSON.stringify(needs),
      pin,
      Date.now(),
      retryOf,
    )[0].id;
  }

  private list(url: URL): Response {
    const limit = Math.min(Number(url.searchParams.get('limit') ?? '50') || 50, 500);
    return Response.json(this.sql<JobRow>('SELECT * FROM jobs ORDER BY id DESC LIMIT ?', limit).map(toJob));
  }

  private cancel(id: number): Response {
    const j = this.job(id);
    if (j.status === 'queued') {
      this.ctx.storage.sql.exec(
        "UPDATE jobs SET status = 'canceled', finished = ? WHERE id = ?",
        Date.now(),
        id,
      );
    } else if (j.status === 'running') {
      // The runner stops it; its lease ends the job if it never answers.
      this.ctx.storage.sql.exec('UPDATE jobs SET cancel = 1 WHERE id = ?', id);
      this.send(j.runner, { type: 'cancel', id });
    } else {
      throw new HttpError(409, `job ${id} already ${j.status}`);
    }
    return Response.json(this.job(id));
  }

  private retry(id: number): Response {
    const j = this.job(id);
    if (j.status === 'queued' || j.status === 'running') throw new HttpError(409, `job ${id} is still ${j.status}`);
    const fresh = this.insertJob(j.spec, j.needs, j.pin, id);
    this.offer();
    return Response.json(this.job(fresh), { status: 201 });
  }

  /** The oldest queued job this runner may take, if any: pinned to it or to no one, every need met, a free slot. */
  private eligible(me: Device): JobRow | undefined {
    const busy = new Map<string, number>();
    for (const r of this.sql<{ needs: string }>(
      "SELECT needs FROM jobs WHERE status = 'running' AND runner = ?",
      me.name,
    )) {
      const p = (JSON.parse(r.needs) as Needs).platform;
      busy.set(p, (busy.get(p) ?? 0) + 1);
    }
    const caps = new Set(me.caps);
    return this.sql<JobRow>(
      "SELECT * FROM jobs WHERE status = 'queued' AND (pin IS NULL OR pin = ?) ORDER BY id",
      me.name,
    ).find((r) => {
      const needs = JSON.parse(r.needs) as Needs;
      return (
        (busy.get(needs.platform) ?? 0) < (me.slots[needs.platform] ?? 0) && needs.caps.every((c) => caps.has(c))
      );
    });
  }

  /** Atomic: no await between choosing the job and taking it, so two Macs can't both get it. */
  private async claim(me: Device): Promise<Response> {
    const r = this.eligible(me);
    if (!r) return new Response(null, { status: 204 });
    const now = Date.now();
    this.ctx.storage.sql.exec(
      "UPDATE jobs SET status = 'running', runner = ?, started = ?, lease_until = ? WHERE id = ?",
      me.name,
      now,
      now + this.leaseMs,
      r.id,
    );
    await this.schedule();
    return Response.json({ ...this.job(r.id), leaseMs: this.leaseMs });
  }

  /** A job this runner holds and that is still running; anything else means stop. */
  private held(id: number, me: Device): Job {
    const j = this.job(id);
    if (j.status !== 'running' || j.runner !== me.name) {
      throw new HttpError(409, `job ${id} isn't yours to run any more (${j.status}); stop it`);
    }
    return j;
  }

  private async renew(id: number, me: Device): Promise<Response> {
    const j = this.held(id, me);
    this.ctx.storage.sql.exec('UPDATE jobs SET lease_until = ? WHERE id = ?', Date.now() + this.leaseMs, id);
    await this.schedule();
    return Response.json({ cancel: j.cancel, leaseMs: this.leaseMs });
  }

  private async appendLog(id: number, me: Device, req: Request): Promise<Response> {
    this.held(id, me);
    const text = await req.text();
    const { used, next } = this.sql<{ used: number; next: number }>(
      // octet_length comes from each row's header; LENGTH would read all of every chunk, on every send.
      'SELECT COALESCE(SUM(octet_length(text)), 0) AS used, COALESCE(MAX(seq), -1) + 1 AS next FROM logs WHERE job_id = ?',
      id,
    )[0];
    // A chunk bigger than the room for a log's end keeps only its own end.
    const room = MAX_LOG_BYTES - LOG_HEAD_BYTES;
    const chunk = text.length > room ? text.slice(-room) : text;
    this.ctx.storage.sql.exec('INSERT INTO logs (job_id, seq, text) VALUES (?, ?, ?)', id, next, chunk);
    if (used + bytes(chunk) > MAX_LOG_BYTES) this.trimLog(id);
    return Response.json({ next: next + 1 });
  }

  /**
   * Keeps a log under MAX_LOG_BYTES by dropping its oldest chunks after the first LOG_HEAD_BYTES,
   * so its end (where a build says how it went) is always there. Readers following it with
   * `after` just skip what was dropped.
   */
  private trimLog(id: number): void {
    // Text is only compared for rows the mark's size, so this reads row headers, not the log.
    const rows = this.sql<{ seq: number; len: number; mark: number }>(
      'SELECT seq, octet_length(text) AS len, (octet_length(text) = ? AND text = ?) AS mark FROM logs WHERE job_id = ? ORDER BY seq',
      bytes(LOG_CUT_MARK),
      LOG_CUT_MARK,
      id,
    );
    let total = 0;
    for (const r of rows) total += r.len;
    let i = rows.findIndex((r) => r.mark);
    if (i < 0) {
      // The first cut: the chunk after the start becomes the mark.
      let head = 0;
      i = 0;
      while (i < rows.length - 1 && head + rows[i].len <= LOG_HEAD_BYTES) head += rows[i++].len;
      if (i >= rows.length - 1) return;
      this.ctx.storage.sql.exec('UPDATE logs SET text = ? WHERE job_id = ? AND seq = ?', LOG_CUT_MARK, id, rows[i].seq);
      total += bytes(LOG_CUT_MARK) - rows[i].len;
    }
    // Never the newest chunk, which just came in.
    for (let j = i + 1; total > MAX_LOG_BYTES && j < rows.length - 1; j++) {
      this.ctx.storage.sql.exec('DELETE FROM logs WHERE job_id = ? AND seq = ?', id, rows[j].seq);
      total -= rows[j].len;
    }
  }

  /** The log from chunk `after` on; `x-next` is where the next read starts, for following it. */
  private readLog(id: number, url: URL): Response {
    this.job(id);
    const after = Number(url.searchParams.get('after') ?? '0') || 0;
    const rows = this.sql<{ seq: number; text: string }>(
      'SELECT seq, text FROM logs WHERE job_id = ? AND seq >= ? ORDER BY seq',
      id,
      after,
    );
    const next = rows.length ? rows[rows.length - 1].seq + 1 : after;
    return new Response(rows.map((r) => r.text).join(''), {
      headers: { 'content-type': 'text/plain; charset=utf-8', 'x-next': String(next) },
    });
  }

  private async finish(id: number, me: Device, req: Request): Promise<Response> {
    this.held(id, me);
    const b = await body<{ status?: unknown; error?: unknown; artifact?: unknown }>(req);
    const status = b.status;
    if (status !== 'succeeded' && status !== 'failed' && status !== 'canceled') {
      throw new HttpError(400, 'status is succeeded, failed or canceled');
    }
    this.ctx.storage.sql.exec(
      'UPDATE jobs SET status = ?, error = ?, artifact = ?, finished = ?, lease_until = NULL WHERE id = ?',
      status,
      typeof b.error === 'string' ? b.error : null,
      b.artifact === undefined ? null : JSON.stringify(b.artifact),
      Date.now(),
      id,
    );
    this.offer();
    return Response.json(this.job(id));
  }

  // ---- leases and wake-ups ----

  /** Wakes at the next lease or join to expire. */
  private async schedule(): Promise<void> {
    const next = this.sql<{ t: number | null }>(
      "SELECT MIN(t) AS t FROM (SELECT lease_until AS t FROM jobs WHERE status = 'running' UNION ALL SELECT expires FROM joins UNION ALL SELECT expires FROM parcels)",
    )[0].t;
    if (next === null) {
      await this.ctx.storage.deleteAlarm();
    } else {
      await this.ctx.storage.setAlarm(next);
    }
  }

  public async alarm(): Promise<void> {
    const now = Date.now();
    for (const r of this.sql<{ id: number; runner: string; cancel: number }>(
      "SELECT id, runner, cancel FROM jobs WHERE status = 'running' AND lease_until <= ?",
      now,
    )) {
      this.ctx.storage.sql.exec(
        "UPDATE jobs SET status = ?, error = ?, finished = ?, lease_until = NULL WHERE id = ?",
        r.cancel ? 'canceled' : 'failed',
        r.cancel ? null : `${r.runner} stopped answering`,
        now,
        r.id,
      );
    }
    this.ctx.storage.sql.exec('DELETE FROM joins WHERE expires <= ?', now);
    this.ctx.storage.sql.exec('DELETE FROM parcels WHERE expires <= ?', now);
    this.offer();
    await this.schedule();
  }

  /** Runners hold a WebSocket so a job reaches them the moment it's queued, not on their next poll. */
  private socket(req: Request, me: Device): Response {
    if (req.headers.get('upgrade') !== 'websocket') throw new HttpError(426, 'expected a WebSocket');
    const pair = new WebSocketPair();
    this.ctx.acceptWebSocket(pair[1], [me.name]);
    return new Response(null, { status: 101, webSocket: pair[0] });
  }

  public async webSocketMessage(ws: WebSocket): Promise<void> {
    // Runners only listen; a message is a keepalive.
    const name = this.ctx.getTags(ws)[0];
    this.ctx.storage.sql.exec('UPDATE devices SET last_seen = ? WHERE name = ?', Date.now(), name);
  }

  private send(name: string | null, msg: unknown): void {
    if (!name) return;
    for (const ws of this.ctx.getWebSockets(name)) {
      try {
        ws.send(JSON.stringify(msg));
      } catch {
        // A socket closing under us; the runner reconnects and claims.
      }
    }
  }

  /** Tells each connected runner that has a job it could take now to claim. */
  private offer(): void {
    for (const r of this.sql<DeviceRow>(
      "SELECT name, kind, caps, slots, version, last_seen FROM devices WHERE kind = 'runner'",
    )) {
      if (this.ctx.getWebSockets(r.name).length && this.eligible(toDevice(r))) {
        this.send(r.name, { type: 'job' });
      }
    }
  }
}

export default {
  async fetch(req: Request, env: Env): Promise<Response> {
    // One owner, one queue: every request goes to the same object.
    return env.QUEUE.getByName('queue').fetch(req);
  },
} satisfies ExportedHandler<Env>;
