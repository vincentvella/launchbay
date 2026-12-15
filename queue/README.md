# launchbay-queue

The shared queue that lets several Macs build for Launchbay without any of them accepting a
connection: every Mac dials out to it over HTTPS. A Cloudflare Worker in front of one Durable
Object, which holds job descriptions, leases, what each Mac can build, and logs. It never holds
signing material, store credentials or secrets. Design: the "runners on a shared queue" doc.

Optional: without a queue configured, Launchbay works entirely on one Mac, as before.

```bash
bun install
bun run test        # the Worker and Durable Object, in the Workers runtime
bun run dev         # wrangler dev on localhost; put SETUP_TOKEN=... in .dev.vars
```

## API

Every route is under `/v1` and takes `Authorization: Bearer <device token>`, except the three
that get a device its token.

| Route | Who | |
| --- | --- | --- |
| `POST /setup` | setup token | The first device, while there are none: `{name, kind}` → `{token}` |
| `POST /join` | anyone | A new Mac asks in: `{name, kind}` → `{code, poll, expires}` (10 minutes) |
| `GET /join/:poll` | anyone | `{status: "pending"}` until approved, then the token, once |
| `POST /approve` | device | `{code}` shown on the joining Mac |
| `DELETE /devices/:name` | device | Revokes a device's token |
| `GET /runners` | device | Each runner: caps, slots, version, online, its running jobs |
| `POST /jobs` | device | `{spec, needs: {platform, caps}, pin?}` → the job |
| `GET /jobs`, `GET /jobs/:id` | device | Newest first (`?limit=`) |
| `GET /jobs/:id/log?after=N` | device | Log chunks from `N`; `x-next` says where to continue |
| `POST /jobs/:id/cancel`, `/retry` | device | Cancel a queued or running job; retry a finished one as a new job |
| `PUT /runner/caps` | runner | `{caps, slots: {ios: 1}, version}` |
| `POST /runner/claim` | runner | The oldest job it can take (every need in its caps, a free slot, pinned to it or no one), or 204 |
| `POST /runner/jobs/:id/renew` | runner | Keeps the lease; `{cancel}` says whether to stop; 409 means it isn't yours any more |
| `POST /runner/jobs/:id/log` | runner | Appends text to the log (8 MB per job) |
| `POST /runner/jobs/:id/finish` | runner | `{status, error?, artifact?}` |
| `GET /runner/ws` | runner | WebSocket: `{type: "job"}` when it has a job to claim, `{type: "cancel", id}` |

A claim holds for `LEASE_MS` (60 s) and is renewed while the build runs; a lease that runs out
fails the job with "<mac> stopped answering". Claims are atomic, so two Macs racing for a job
can't both get it.
