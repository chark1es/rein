# Self-hosting rein-connect

`rein-connect` is the relay: OIDC login, device/user/machine records, pairing, presence,
the opaque `/relay` WebSocket, audit and usage. It never sees prompt or terminal content
(ADR-010). There is no hosted default and no compiled-in issuer (ADR-018, ADR-025); a
deployment must supply a public URL, Postgres, a key-encryption key (KEK) and at least one
OIDC provider.

The image is built from `deploy/Dockerfile` and published on release tags to
`ghcr.io/chark1es/rein-connect` for `linux/amd64` and `linux/arm64`; the reference stack is
`deploy/docker-compose.yml`, pinned to that image. Everything below is deployment configuration,
not code.

A Helm chart for Kubernetes lives at [`packaging/helm/rein-connect`](../packaging/helm/rein-connect/values.yaml)
(Deployment, Service, Ingress, PodDisruptionBudget, optional in-chart Postgres or external
database, chart-managed or existing Secret). The release process is in
[release.md](release.md).

## 1. Quick start (local)

```bash
cp deploy/.env.example deploy/.env
# Fill REIN_PG_PASSWORD, REIN_CONNECT_KEK and REIN_CONNECT_SIGNING_KEY:
openssl rand -base64 32   # KEK
openssl rand -base64 32   # signing seed

docker compose -f deploy/docker-compose.yml up -d --wait
curl -fsS http://localhost:8787/healthz    # "ok"
curl -fsS http://localhost:8787/readyz     # {"status":"ready"}
```

The compose file starts `postgres:17-alpine` and the relay. Postgres is the system of record
(ADR-012); the relay applies `crates/rein-connect/migrations/` at boot, so there is no
separate migrate step and no SQLite file to back up.

`REIN_CONNECT_ALLOW_INSECURE=true` is required when the public URL is `http://` or when an
OIDC issuer is not HTTPS. Do not use it in production.

### Build from the working tree

The base compose file is pinned to the published image, so a deployment never silently builds
local code. To build the same stack from a checkout, add the build override:

```bash
docker compose -f deploy/docker-compose.yml \
               -f deploy/docker-compose.build.yml up -d --build
```

Set `REIN_CONNECT_IMAGE` to tag the local build differently from the published image.

### Kubernetes

```bash
helm install rein packaging/helm/rein-connect \
  --namespace rein --create-namespace \
  --set config.publicBaseUrl=https://connect.example.com \
  --set config.allowInsecure=false \
  --set ingress.enabled=true --set ingress.hosts[0].host=connect.example.com
```

With the defaults the chart runs Postgres in-cluster. For a managed database set
`postgres.enabled=false` and either `externalDatabase.url` or its host/user/password fields.
Set `secrets.existingSecret` to a Secret containing `database-url`, `kek`, `signing-key` (and
`postgres-password` when Postgres is in-cluster); otherwise the chart generates and reuses them
across upgrades. Pass `config.oidcProviders` as the same JSON array described below.

### Upgrading an h4rn deployment

rein was called h4rn up to 1.3 (ADR-066). A 2.0 relay reads the same database: no table,
column or migration changed. The compose files carry an h4rn deployment over with its
variables as they are:

- Every `REIN_*` variable in `deploy/docker-compose.yml` and `deploy/coolify.compose.yml`
  falls back to its `H4RN_*` name (`H4RN_PG_PASSWORD`, `H4RN_CONNECT_KEK`, and so on, and
  the optional OrbitID profiles' `H4RN_ORBITID_IMAGE`, `H4RN_ORBITID_PORT` and
  `H4RN_ORBITID_ALT_PORT`). The
  only exception is `H4RN_CONNECT_IMAGE`: it names a 1.x image, which reads only `H4RN_*`.
- While `H4RN_PG_PASSWORD` is set, the Postgres role and database default to `h4rn`; without
  it they default to `rein`. `REIN_PG_USER`/`REIN_PG_DATABASE` (or 1.x's
  `H4RN_PG_USER`/`H4RN_PG_DATABASE`) always win. Compose cannot choose between two defaults,
  so the Postgres entrypoint and health check make that choice, and the relay gets one
  database URL per case and reads `REIN_CONNECT_DATABASE_URL` before `DATABASE_URL`.
- The volume stays attached: `deploy/coolify.compose.yml` keeps the `postgres-data` key, and
  `deploy/docker-compose.yml` keeps the project name `h4rn`, so its volume is still
  `h4rn_postgres-data`.

Renaming the variables to `REIN_*` later is optional. Once `H4RN_PG_PASSWORD` is gone, set
`REIN_PG_USER=h4rn` and `REIN_PG_DATABASE=h4rn` so the role and database stay the old ones.
Keep the KEK and signing key values: they decrypt stored provider tokens and sign live
sessions. The relay process also reads any `H4RN_CONNECT_*` variable whose `REIN_CONNECT_*`
name is unset, and logs a deprecation warning naming it.

Helm has no such fallback, and the chart's resources were named after `h4rn-connect`. Upgrade
an h4rn-connect 1.x release with `--set nameOverride=h4rn-connect --set
postgres.auth.username=h4rn --set postgres.auth.database=h4rn` so it keeps its StatefulSet,
volume, Secret and database. Without the name override the chart refuses to render while the
1.x release's Deployment is in the namespace, rather than starting a second, empty database.
An external database needs nothing: its URL names it.

Phone pushes: Android devices keep the package name they registered with, so 1.x phones still
get alerts as long as the Firebase project lists both `dev.h4rn.app` and `dev.spwnd.rein`. iPhones
work the same way: a 2.0 iPhone registers its bundle id and gets alerts under that APNs topic, and
a 1.x iPhone, which registers none, gets them under `REIN_CONNECT_APNS_TOPIC` (default
`dev.h4rn.app`, as in 1.x). A relay that set `H4RN_CONNECT_APNS_TOPIC` for its own build keeps it,
and adds the 2.0 build's bundle id to `REIN_CONNECT_APNS_TOPICS`. A 1.x relay sends every iPhone
under its one topic, so 2.0 iPhones get alerts once the relay runs 2.0.

A `RUST_LOG` that names `h4rn_connect` keeps working (the relay maps it to `rein_connect`),
and an `./h4rn-connect.toml` file is still read when there is no `./rein-connect.toml`.

Clients need nothing: 1.x apps and daemons keep working against a 2.0 relay, and 2.0 apps and
daemons against a 1.x relay (the wire names that changed are sent and accepted under both
names; ADR-066 lists them). The exception is a browser sign-in from a desktop or phone app
newer than 2.0.0: it always sends `rein://callback`, which a 1.x relay listing only `h4rn://callback`
refuses, so update the relay first (device-code sign-in still works). OIDC providers that list
`h4rn://callback` keep working for 1.x phones; add `rein://callback` for the 2.x apps.

#### Renaming your relay's domain: keep the old one as an alias

Apps and daemons store the relay URL they signed in with. When you move the relay to a new
domain (h4rn.example to rein.example, say), keep serving the old domain from the same relay and
list it as an alias:

```bash
REIN_CONNECT_PUBLIC_BASE_URL=https://rein.example
REIN_CONNECT_PUBLIC_BASE_URL_ALIASES=https://h4rn.example
```

- The relay treats a pairing made for either domain as its own, so a daemon still signed in on
  the old domain can be paired from a phone signed in on the new one, and the reverse. Pairing
  QR codes and links the relay hands out always name `REIN_CONNECT_PUBLIC_BASE_URL`, so make
  that the domain new apps use (2.0 apps default to it). A 2.0 app compares a QR's relay with
  the one it is signed in to before claiming it, so an app signed in on the old domain asks to
  sign in on the new one when it scans such a QR.
- Sign-in works on both domains. For the hosted web app, register
  `https://<each domain>/app/auth/callback` on the provider for every domain people open it on.
- Everything else (sessions, guest links, the relay socket) already works on any domain that
  reaches the relay. Aliases must use the same scheme as the base URL (https in hosted mode).
  A browser that loads a web UI from both domains needs both in `REIN_CONNECT_CORS_ORIGINS`.
- Keep the alias while 1.x apps and daemons that stored the old domain are in use.

## 2. Configuration

Environment variables win over the optional TOML file. The file is read from
`REIN_CONNECT_CONFIG`, otherwise `./rein-connect.toml` when present. The same keys work in
both, using the snake_case names shown below.

| Variable | Default | Purpose |
|---|---|---|
| `REIN_CONNECT_PUBLIC_BASE_URL` | required | URL clients use, no trailing slash. Must be HTTPS in hosted mode. Links the relay hands out name it. |
| `REIN_CONNECT_PUBLIC_BASE_URL_ALIASES` | empty | Comma-separated further URLs that reach this relay, such as its domain before a rename. Pairings and login callbacks on them are accepted. Same scheme as the base URL. See "Renaming your relay's domain". |
| `REIN_CONNECT_BIND` | `127.0.0.1:8787` | Listen address. Containers set `0.0.0.0:8787`. |
| `REIN_CONNECT_DATABASE_URL` (or `DATABASE_URL`) | required | Postgres connection string. |
| `REIN_CONNECT_DATABASE_MAX_CONNECTIONS` | `16` | Most Postgres connections the relay holds. Raise it for thousands of computers, and keep it below Postgres's own `max_connections` (100 by default). |
| `REIN_CONNECT_DATABASE_STATEMENT_TIMEOUT_SECS` | `30` | Postgres cancels a statement that runs longer, so a hung query gives its connection back. `0` turns the limit off. Migrations run without it, and the retention sweep deletes in batches of 5,000 rows to stay inside it. |
| `REIN_CONNECT_KEK` | required | 32 bytes, base64 or hex. Envelope-encrypts provider refresh tokens, the refresh-successor window (ADR-016), synced skills, and phone alerts while they wait in `push_outbox` (ADR-219). |
| `REIN_CONNECT_SIGNING_KEY` | generated per boot in self-hosted mode | 32-byte Ed25519 seed for rein access tokens. Required in hosted mode so sessions survive a restart. |
| `REIN_CONNECT_MODE` | `self_hosted` | `self_hosted` or `hosted`. Hosted requires HTTPS and a stable signing key. |
| `REIN_CONNECT_CORS_ORIGINS` | empty | Comma-separated browser origins. Empty disables CORS. Native clients do not need it. |
| `REIN_CONNECT_WEB_DIR` | empty (`/srv/site` in `deploy/docker-compose.yml`) | Directory served at `/`, such as the built web UI or the website (ADR-071). Empty disables static serving. |
| `REIN_CONNECT_OIDC_PROVIDERS` | `[]` | JSON array of provider objects (below). |
| `REIN_CONNECT_TRUST_FORWARDED_FOR` | `false` | Use `X-Forwarded-For` for rate limiting. Only when every way into the relay passes through your proxies. |
| `REIN_CONNECT_FORWARDED_FOR_HOPS` | `1` | How many proxies in front of the relay append to `X-Forwarded-For`. With `REIN_CONNECT_TRUST_FORWARDED_FOR=true` the relay reads the client's address that many entries from the right, because entries further left are whatever the client sent. Behind a CDN and a reverse proxy (Cloudflare in front of Traefik) set `2`. Every path into the relay must pass through exactly that many trusted proxies. |
| `REIN_CONNECT_ALLOW_INSECURE` | `false` | Allow HTTP public URLs/issuers. Local development only. |
| `REIN_CONNECT_SESSION_TTL_SECS` | `600` | rein access-token lifetime. |
| `REIN_CONNECT_REFRESH_TTL_SECS` | `2592000` | Refresh-token lifetime (30 days). |
| `REIN_CONNECT_PAIRING_TTL_SECS` | `300` | Pairing lifetime. The product contract is five minutes; values above one hour are rejected. |
| `REIN_CONNECT_REFRESH_GRACE_SECS` | `30` | Window in which a retried rotation receives the same successor (ADR-011). |
| `REIN_CONNECT_RATE_PER_IP_PER_MINUTE` | `240` | General API requests per IP per minute. `0` disables. |
| `REIN_CONNECT_RATE_AUTH_PER_MINUTE` | `30` | Login/device-grant requests per IP per minute. |
| `REIN_CONNECT_RATE_PAIRING_PER_HOUR` | `60` | Pairing creates and claims per IP per hour. |
| `REIN_CONNECT_RATE_RELAY_CONNECTS_PER_MINUTE` | `120` | Relay upgrades per IP per minute. |
| `REIN_CONNECT_RATE_PAIRING_CODE_PER_HOUR` | `10` | Short-code claim attempts per user and per IP per hour. |
| `REIN_CONNECT_RATE_ACTIVITY_PER_MINUTE` | `120` | Thread activity updates one computer may turn into phone alerts per minute. Past it the relay keeps only each thread's latest state and sends those when the minute is up. `0` disables. |
| `REIN_CONNECT_PAIRING_ATTEMPTS` | `10` | Failed claims before a pairing is burned. |
| `REIN_CONNECT_FCM_SERVICE_ACCOUNT` | unset | Firebase service-account JSON, or a path to that file. Unset means Android push is off (ADR-051). |
| `REIN_CONNECT_FCM_TOKEN_URL` | `https://oauth2.googleapis.com/token` | OAuth2 token endpoint; tests point it at a mock. |
| `REIN_CONNECT_FCM_URL` | `https://fcm.googleapis.com` | FCM v1 base URL; tests point it at a mock. |
| `REIN_CONNECT_APNS_KEY` | unset | APNs auth key (`.p8` PEM), or a path to that file. With the key id and team id it enables iOS push (ADR-052); any of the three unset means iOS push is off. |
| `REIN_CONNECT_APNS_KEY_ID` | unset | Key ID of `REIN_CONNECT_APNS_KEY`. |
| `REIN_CONNECT_APNS_TEAM_ID` | unset | Apple Developer team id that owns the key. |
| `REIN_CONNECT_APNS_TOPIC` | `dev.h4rn.app` | APNs topic for an iPhone registration that names no app; only h4rn 1.x phones do (ADR-066). |
| `REIN_CONNECT_APNS_TOPICS` | `dev.spwnd.rein,dev.h4rn.app` | Bundle ids an iPhone may register with; each phone's alerts go out under its own as the APNs topic. `REIN_CONNECT_APNS_TOPIC` is always allowed. |
| `REIN_CONNECT_APNS_URL` | `https://api.push.apple.com` | APNs base URL; tests point it at a mock, and a development build needs `https://api.sandbox.push.apple.com`. |
| `REIN_CONNECT_PUSH_GROUP_WINDOW_MS` | `1000` | Window that groups simultaneous transitions into one alert. |
| `REIN_CONNECT_PUSH_COMPLETION_MAX_AGE_SECS` | `120` | Finished work older than this never alerts, and a finish a provider turned away is not tried again past this age (ADR-219). |
| `REIN_CONNECT_GUEST_ANSWER_TIMEOUT_SECS` | `120` | How long Connect waits for a relayed guest exchange's answer before forgetting the exchange. |
| `REIN_CONNECT_RELAY_MAX_FRAME_BYTES` | `8388608` | Largest relay frame payload a device may send (8 MiB). The relay socket refuses a larger WebSocket message and closes; a larger decoded payload is answered `frame_too_large`. |
| `REIN_CONNECT_RELAY_QUEUE_DEPTH` | `1024` | How many data frames (session data, guest requests and chunks) one relay socket may have waiting to be written. |
| `REIN_CONNECT_RELAY_QUEUE_BYTES` | `4194304` | How many bytes of those frames one relay socket may have waiting (4 MiB; at least 64 KiB). Session data for a device that is further behind is dropped at once, never waited for; the encrypted session resends it, and the session stays open. A guest link's request is different: its own request task waits for room (10 s for a request, 30 s for an upload chunk) and fails if the computer's socket goes away meanwhile. Errors, presence, session opens and closes have their own small reserves and still get through; a device that lets its error or close reserve fill has stopped reading and is disconnected, while an open past its reserve is refused on its own (ADR-089). |
| `REIN_CONNECT_RETENTION_SWEEP_SECS` | `3600` | How often the retention sweep deletes expired sign-in state (ADR-070). `0` turns it off. |
| `REIN_CONNECT_AUDIT_RETENTION_DAYS` | `90` | Audit-log rows older than this many days are deleted by the sweep. `0` keeps them while the account exists. |
| `REIN_CONNECT_USAGE_RETENTION_DAYS` | `0` | Synced usage rows older than this many days are deleted by the sweep. `0` keeps them while the account exists. |
| `REIN_CONNECT_REVOKED_DEVICE_RETENTION_DAYS` | `30` | Removed devices, and computers none of whose devices is left, are deleted this many days after removal. `0` keeps them while the account exists. |
| `REIN_CONNECT_PUSH_DEVICE_RETENTION_DAYS` | `270` | A phone's push registration that the app has not renewed in this many days is deleted (the app renews it each time it opens; FCM expires an idle token after 270 days). `0` keeps them. A removed device's registrations go on every sweep. |
| `REIN_CONNECT_RELAY_CREDENTIAL_RECHECK_SECS` | `300` | How often the relay re-reads the sign-in of every open relay socket and closes those whose session was revoked or ran out. `0` turns the check off. |

`RUST_LOG` controls tracing. The relay logs metadata (ids, status,
frame sizes), never payloads or secrets.

### OIDC providers

`REIN_CONNECT_OIDC_PROVIDERS` is a JSON array:

```json
[
  {
    "id": "orbitid",
    "display_name": "OrbitID",
    "issuer": "https://auth.example.com",
    "client_id": "oa_...",
    "client_secret": "...",
    "scopes": ["openid", "profile", "email", "offline_access"],
    "redirect_uris": ["rein://callback"],
    "device_grant": true
  }
]
```

- `id` is the path segment in `/v1/auth/<id>/...`; lowercase letters, digits and `-`.
- `issuer` must be root-mounted (no path prefix) with no trailing slash. The relay normalises
  the trailing slash but rejects a prefix because OrbitID's TS discovery only answers at the
  root.
- `scopes`: `openid` and `offline_access` are added automatically. OrbitID treats scopes as an
  allowlist, so register the same set on the application.
- `redirect_uris` is an exact-match allowlist. The desktop and phone apps always sign in with
  `rein://callback`; list it here and on the provider. A browser-served UI returns to
  `<its origin>/auth/callback`; list that only if you serve the web UI at the root. The hosted
  web app at `/app/` returns to `<relay URL>/app/auth/callback`, which the relay accepts on its
  own (see below), but the provider must still list it. Desktop apps up to
  and including 2.0.0 sign in through `http://127.0.0.1:47812/auth/callback` instead: keep
  that entry here and on the provider until every desktop app that signs in to your relay
  has updated.
- `device_grant` only enables the local policy; the provider must also advertise
  `device_authorization_endpoint` (OrbitID has it off by default).

While the relay's web directory holds the web app (`app/index.html`), it also accepts
`${PUBLIC_BASE_URL}/app/auth/callback` and the same path under each of
`REIN_CONNECT_PUBLIC_BASE_URL_ALIASES`, exactly (ADR-098). Register each one the provider should
redirect to. Relays up to 2.9.1 also had a callback of their own, `/v1/auth/<id>/callback`. It is
gone (ADR-291): take it off the provider's list.

### OrbitID

Register the application through the Backend API (the dashboard refuses non-HTTP redirect
URIs):

```bash
SK=sk_...                                   # orbitid keys / derived secret
curl -sS -X POST "$ORBITID_URL/v1/oauth_applications" \
  -H "Authorization: Bearer $SK" -H "Content-Type: application/json" \
  -d '{"name":"rein-connect",
       "redirect_uris":["rein://callback"],
       "scopes":"openid profile email offline_access",
       "public":false,"consent_screen_enabled":false,"pkce_required":true}'
```

Enable the device grant for daemons:

```bash
curl -sS -X PATCH "$ORBITID_URL/v1/instance" \
  -H "Authorization: Bearer $SK" -H "Content-Type: application/json" \
  -d '{"oidcProvider":{"deviceAuthorizationEnabled":true}}'
```

Use the returned `client_id`/`client_secret` in the provider JSON. If consent is enabled,
`/oauth/authorize` redirects to `application.homeUrl` (default `http://localhost:3000`), so
set that to the provider's own URL or keep consent disabled for automated deployments.

The optional compose profile runs a local OrbitID for development (build its image first):

```bash
docker build -t orbitid:local /path/to/orbitid
docker compose -f deploy/docker-compose.yml --profile orbitid up -d --wait
```

## 3. TLS, proxy and static web

Terminate TLS at a reverse proxy (Caddy, nginx, Traefik, a cloud load balancer) and forward
both `/` and `/relay` to the same port. WebSocket upgrades need `Connection`/`Upgrade`
forwarding; no other special routing is required.

A certificate from a private certificate authority works once that authority is installed on each device.
The Android app trusts authorities the person installed, which also lets whoever holds that authority's
key intercept the app's sign-in; read
[the trade-off](mobile.md#a-rein-connect-server-behind-a-private-ca) before you hand one out. A
public certificate (Let's Encrypt, also by DNS challenge for a private address) avoids it.

Set `public_base_url` to the externally visible HTTPS URL. If the proxy does not overwrite
`X-Forwarded-For`, leave `REIN_CONNECT_TRUST_FORWARDED_FOR=false` so clients cannot spoof
their source address and evade rate limits. When you trust it, set
`REIN_CONNECT_FORWARDED_FOR_HOPS` to the number of proxies that append to the header (one
reverse proxy: `1`; a CDN in front of it: `2`). The relay reads the entry that many from the
right; reading the leftmost entry, as rein 2.7 and earlier did, trusted whatever the client
sent. Every way into the relay must pass through exactly that many trusted proxies: if the
relay's port, or the reverse proxy behind a CDN, can also be reached directly, a client can
add an entry of its own and choose the address the relay reads. Close those paths (firewall
the origin to the CDN's ranges) or leave trust off. `deploy/docker-compose.yml`,
`deploy/coolify.compose.yml` and the Helm chart (`config.forwardedForHops`) pass the setting
through. Rate limits key an IPv6 client by its /64, because one host may use any address in
it; the address stored with a sign-in is the client's own.

To serve the web app from the relay, build it and put it at `app/` in the web directory:

```bash
bun install && bun run --cwd apps/web build
mkdir -p /srv/rein/web/app && cp -R apps/web/dist/. /srv/rein/web/app/
REIN_CONNECT_WEB_DIR=/srv/rein/web
```

The web app (ADR-098) is the desktop app in a browser tab at `<relay URL>/app/`. It signs in
to the relay that serves it with the same OIDC flow as the apps and lists the account's
computers; a tap connects one through the relay. It signs in only to that relay: it has no
relay chooser, and a link for another relay tells the person to open that relay's own `/app/`.
Each relay that should offer the web app serves its own. It can't use a `reind pair --direct`
link that offers a `ws://` address, loopback included, which its policy (`connect-src 'self'
wss:`) blocks, or one that is incomplete or damaged, whether it is pasted or opened as
`/app/?pair=`; computers reach it through rein-connect. A usable `/app/?pair=` link is only offered
on Add a computer, and pairs only when the person chooses **Connect** (ADR-230). It has no plaintext local-daemon mode
either: it drops a `?token=` or `?daemon=` link unread. To enable it:

1. Serve it as above (the `site` image below already includes it at `/app/`).
2. Register `<relay URL>/app/auth/callback` with the identity provider, once for
   `REIN_CONNECT_PUBLIC_BASE_URL` and once for each alias people open it on. The relay accepts
   those redirects without a `redirect_uris` entry; listing them there too is harmless.

The app's demo switch (`demo.example.com` as the server, ADR-069) opens the website's sandboxed
demo at `<relay URL>/demo/`, which only the website build (`apps/site`, the `site` image) has. The
app asks for `/demo/index.html` first; on a relay that serves only `app/` it stays where it is,
signed in as before, and says this relay doesn't host the demo.

Every response from the web directory carries a Content-Security-Policy and
`X-Content-Type-Options: nosniff`, picked by the path the relay resolves (percent-decoded, `.` and
empty segments dropped, case ignored, so no spelling of a path escapes its policy):

- `/app/`: scripts only from the relay, `'wasm-unsafe-eval'` for the transport,
  `connect-src 'self' wss:`, `frame-ancestors 'none'`, plus `Referrer-Policy: no-referrer`.
  `/app/preview-frame.html`, which renders HTML previews, gets the preview's own policy inside a
  CSP sandbox instead.
- `/demo/`: a CSP sandbox without `allow-same-origin`, so the demo runs on an opaque origin and
  can't reach the web app's storage, plus `Access-Control-Allow-Origin: *` for its own files and
  a policy like the app's.
- Everything else (the website, its 404 page, any other file you put there):
  `script-src 'self'`, `object-src 'none'`, `base-uri 'self'`, `frame-ancestors 'none'`,
  `connect-src 'self' https://api.github.com`. Pages with inline scripts need them moved into
  files.

If a reverse proxy adds its own CSP to these paths, it must not be looser, it must keep
`'wasm-unsafe-eval'` for `/app/`, and it must keep the sandbox on `/demo/`. Another static host
can serve `app/` too, but then it must send those headers itself, and it must be the relay's own
origin for the redirect above.

A path with no file gets the `index.html` of its nearest directory below the root that has
one, so an app built for a sub-path can route by path. Other paths get the root `index.html`
with a 404. Paths under `/v1` and requests other than GET or HEAD keep the relay's plain 404.

The rein website (`apps/site`) is served the same way, with its live demo at `/demo/` and the
web app at `/app/`. `deploy/docker-compose.yml` builds it under the `site` profile, copies it
into the `site` volume the relay mounts at `/srv/site`, and the relay serves it on its own port:

```bash
docker compose -f deploy/docker-compose.yml --profile site up -d --build
```

It describes the hosted service at rein.spwnd.dev, so most self-hosted relays leave it out.

## 4. Operations

- **Health:** `GET /healthz` is liveness (`ok`), `GET /readyz` also checks Postgres.
- **Migrations:** applied automatically at startup from the embedded directory. Back up
  Postgres before upgrading a deployment.
- **Secrets:** the KEK decrypts provider refresh tokens and the rotating-refresh successor.
  Rotating it without re-encrypting those rows logs users out. Keep it out of images and
  environment examples that are committed.
- **Restart behaviour:** with a signing key set, access tokens stay valid across restarts.
  Without one in self-hosted mode, sessions end on restart (deliberate warning at boot).
- **Stopping and redeploying:** on SIGTERM (what Docker and Coolify send) or SIGINT the relay
  stops accepting connections, closes every relay WebSocket with close code 1012 ("service
  restart", reason `relay_restarting`), waits up to 10 s for sockets to finish and HTTP requests
  in flight, then exits (ADR-089). Daemons and apps reconnect within a few seconds and do not
  treat the close as a failure; connections on the direct and Tailscale paths are not touched.
  Set `stop_grace_period: 15s` on the relay container (the compose files in `deploy/` do):
  Docker's default of 10 s equals the drain, so without it Docker may kill the relay before the
  drain finishes. On Kubernetes the default 30 s termination grace period is already enough. A
  relay that is draining answers new `/relay` upgrades with `503 relay_restarting`.
- **Many computers:** a relay with more than 200 computers online asks them, in the close reason, to
  come back spread over a longer time: one second for every 200, a minute at most (ADR-290). Computers
  on 2.9.1 or older still all return within 1.5 s. Every computer and app holds a socket, so the
  container needs room for that many open files (the compose files set 524,288), and so does a proxy
  in front of it. Run one relay: sockets, rate limits and the proof cache live in its memory, so a
  second one does not share the load, it splits the computers from their devices.
- **Dead connections:** the relay pings every socket every 15 s and drops one it has heard
  nothing from for 45 s, so a laptop that went to sleep shows offline within a minute and its
  open sessions end at the other side. A proxy in front of the relay must allow WebSocket
  connections to stay open longer than that without traffic of their own (most idle timeouts
  are 60 s or more; the pings count as traffic).
- **Presence:** the `presence` table records when the relay last heard from each daemon
  (`last_seen_at`, refreshed about once a minute while it is connected, and set to its last
  frame when it disconnects). `GET /v1/machines` and presence pushes return it with
  `online_since`, so apps can say "offline since 14:02". The relay groups heartbeats from
  up to 256 daemons per write. A delayed heartbeat cannot move the timestamp backwards
  or bring an offline computer back online. The last daemon socket to publish online
  remains responsible for going offline if a replacement fails its credential check.
  For overlapping connections, use `connection_id` and `event_at` in the metadata of
  `relay.connected` and `relay.disconnected` to trace the order across audit writers.
- **Revocation** works offline. `DELETE /v1/devices/{id}` revokes the device's sessions and
  disconnects its relay sockets. Revoking a computer’s current daemon also removes its machine,
  hosts, pairings and account links and revokes the linked desktop apps.
- **Machine removal** uses `DELETE /v1/machines/{id}?daemon_device_id={daemon_device_id}` from
  a signed-in app. Use the daemon ID returned by `GET /v1/machines`, even when that device was
  already revoked. Omit the query parameter when the ID is null. A mismatch returns
  `409 machine_changed` so a stale request cannot remove a replacement installation.
  The response lists the deleted `machine_id` and `revoked_device_ids`. Device removal also
  returns these fields with `?receipt=true`, with a null machine ID when only a device left.
  Without this parameter the device endpoint retains its empty 204 response.
- For a previous installation, use `DELETE /v1/devices/{id}/previous-installation`.
  It returns a removal receipt or `409 machine_changed` if the installation now owns a computer.
  Older relays do not support this path. Never retry it as an unconditional device removal.
- **Sign-ins that end:** a relay socket closes when the sign-in it was opened with ends, not
  only when the device is removed or signs out (ADR-218). A refresh token presented twice
  (a copied token) revokes its session family, and every socket opened under that family closes
  at once with close code 4001 and reason `credential_revoked`. Every 5 minutes
  (`REIN_CONNECT_RELAY_CREDENTIAL_RECHECK_SECS`) the relay also re-reads all open sockets' sign-ins
  in one batched query and closes, with code 4001 and reason `credential_expired`, any whose
  session was revoked or ran out. Apps and daemons reconnect as after any drop and sign in with a
  fresh token, or learn that their sign-in is gone. If the database cannot answer the check, no
  socket is closed for it.
- **Slow database:** once a relay socket is up, its read loop never waits on a Postgres query
  (ADR-218). Session opens are authorised in their own task, with the data sent right behind an
  open held for it and delivered in order once the session is registered, even if the session is
  closed and opened again meanwhile. At most half the database pool
  (`REIN_CONNECT_DATABASE_MAX_CONNECTIONS`) checks opens at once. Each computer's thread
  activity is turned into alerts by one task of its own, across reconnects, and a daemon's
  hello is recorded by the socket's ordered writer. A slow database delays a new session or an
  alert, never the traffic of sessions that are already open.
- **Account deletion:** `DELETE /v1/me` with `{"confirm": "DELETE"}` deletes the caller's
  account in one transaction (ADR-068): identities, machines, devices and keys, sessions,
  pairings, presence, the provider refresh token, usage, account-limit snapshots, skill sync,
  push registrations and thread states, and the account's audit-log rows, device grants and
  pending sign-ins. It then closes the account's relay sockets and revokes the provider
  refresh token. A daemon may not call it (`403 account_delete_forbidden`); a missing or wrong
  word answers `400 confirmation_required`. It is rate limited per IP like the auth endpoints.
  The sign-in provider's own account (OrbitID) is not touched. People reach it from
  Settings → Account & relay → Delete account. To delete an account by hand (a request by
  email), run the same statements as `Store::delete_account` in one transaction, with
  `$1` the user's id: delete from `audit_log` where `user_id = $1` or the actor is one of the
  user's devices, from `device_authorizations` and `auth_flows` started by the user's devices
  or their keys, then `DELETE FROM users WHERE id = $1`; everything else cascades. Done by
  hand, the account's open relay sockets stay up until they drop or the relay restarts, but
  nothing can sign in or refresh with them again.
- **Retention:** a background sweep runs hourly, first a minute after start (ADR-070). It
  deletes login flows, device grants and unclaimed pairings a day after they expire, refresh
  sessions (with the IP address and user agent of their last renewal) a day after their token
  expires, and account-limit snapshots older than 24 hours. Every refresh rotates the token and
  keeps the old row, so a replay of the old token revokes the whole session family (ADR-011).
  Once the 30 s refresh grace has passed, the old row keeps only what that check needs: its sealed
  successor token, IP address and user agent are cleared, and it goes with the expiry sweep a day
  after its token expires. Push de-duplication rows go
  after 30 days untouched. Removed devices are deleted 30 days after removal
  (`REIN_CONNECT_REVOKED_DEVICE_RETENTION_DAYS`), with their keys, pairings and presence; their
  audit rows stay with the actor cleared. A computer goes once every device on it is gone or was
  removed that long ago. Push registrations go once their device is removed, once FCM or APNs
  has refused their token three times over at least a day (ADR-219), and when the app
  has not renewed them in 270 days (`REIN_CONNECT_PUSH_DEVICE_RETENTION_DAYS`). Every alert is
  written to `push_outbox` (sealed with the KEK) just before it is sent and deleted once
  delivered, replaced or given up. It is tried for at most 10 minutes; a row whose time is up is
  deleted the next time a relay's outbox loop looks (within 30 s while one runs, or when one
  starts, with or without push credentials), so rows can outlast 10 minutes only while no relay
  is running. A relay with push off still writes alerts for registered phones, for any relay that
  has the credentials, and deletes them when their time is up. Audit rows are
  kept 90 days (`REIN_CONNECT_AUDIT_RETENTION_DAYS`;
  `0` keeps them while the account exists) and usage rows while the account exists unless
  `REIN_CONNECT_USAGE_RETENTION_DAYS` sets a window; if you change either, say so in your
  privacy policy. Vault edit decisions (`vault_edits`) go after 30 days. Each sweep that deletes
  anything logs the counts per table.
- **Vault (memory, projects, instructions; ADR-248, [sync-vault.md](sync-vault.md)):** migration
  `0022_vault.sql` adds `users.vault_sync` (off by default) and `vault_sync_revision`, and five
  tables: `vault_keys` (one row per key epoch: a random key id, never the key), `vault_key_wraps`
  (each epoch's key sealed by one daemon to another; the relay cannot open them), `vault_clock`
  (the account's write sequence and live/deleted record counts), `vault_records` (the latest
  revision of each record: kind, an opaque HMAC id, revision, sequence, epoch, edit id, author
  device, a delete flag, nonce and padded ciphertext) and `vault_edits` (what the relay decided
  for each accepted edit, kept 30 days, at most 500,000 per account). Nothing in them is readable
  without a key only the account's daemons hold. Deleted records stay as tombstones (at most
  250,000 per account at 1 KiB, beside 50,000 live ones at 16 KiB). The counts in `vault_clock`
  are kept by the relay; if you change `vault_records` by hand, fix them too. Account deletion
  removes all of it with the user row; revoking a device deletes the wraps to and from it. A
  person can reset the account's vault from an app (`POST /v1/vault/reset`), which deletes its
  keys, wraps, records and decisions. A relay without the migration answers 404 and daemons keep
  everything local.
- **Muted finished turns (ADR-269):** migration `0023_push_finished.sql` adds
  `push_devices.finished` (on by default). A phone that turns it off gets no alert for a
  completed turn. While relays of both versions share the database, one from before the
  migration still sends that phone every alert. Migration `0024_push_clears.sql` adds
  `push_devices.clears` (off by default): an Android app that sets it has the thread's old
  notification removed by a muted finish.
- **Audit:** `/v1/audit` is metadata-only and cursor-paged (`before_id`, `limit`). Pairing,
  device, host and logout events are recorded, and so is a replayed refresh token that revoked
  its session family; a routine token refresh is not (it happens every ten minutes per device).
  Payloads and secrets never are. A signed-in
  daemon also mirrors remote-action records (`thread.created`, `terminal.opened`,
  `file.written`) to `POST /v1/audit`, and keeps a local first copy even when offline.
- **Usage:** `POST /v1/usage` appends to the durable ledger (ADR-024).
- **Account limits:** a signed-in daemon `PUT`s its own account-limits snapshot to
  `/v1/account-limits` (only a machine's daemon may; one row per machine, replaced on write,
  at most 256 KiB, merge fields cleared) and any device of the user `GET`s every machine's latest
  one from the last 24 hours, `stale` after 15 minutes (ADR-065). Snapshots hold account labels
  (emails), plans, windows and hashed identities, never keys or tokens. Daemons treat a 404 from an
  older deployment as "this machine only", so upgrade connect (migration `0011`) to share them.

### Daemon login, pairing and addresses

Signing in on the desktop app signs that computer's daemon in too (ADR-096): the
daemon starts a device grant and the app approves it with its own session
through `POST /v1/auth/device/approve` (`{ grant_id, user_code }`, authenticated
and DPoP-signed like every `/v1` call). The relay accepts it from any app
device of the account (`desktop`, `mobile` or `web`; ADR-121), for a pending,
unexpired `daemon` grant whose code matches and whose key is not revoked, and
registers the daemon and its machine under the caller's account. Approving, and
looking a computer up by its code (`POST /v1/auth/device/lookup`), share one
budget of `REIN_CONNECT_RATE_AUTH_PER_MINUTE` per account and, beside it, the
same number per client address, so accounts made by one guesser share their
address's budget. Approvals are audited (`auth.device_approved`,
`auth.device_approve_refused`).

A code typed into the app can match a waiting computer of any account, so the
codes your identity provider issues for its device grant must be hard to guess:
**at least 40 bits of entropy**, such as eight characters from a 32-letter
alphabet (what OrbitID issues) or ten random digits. A provider with six-digit
codes (about 20 bits) is not safe for this: within the rate limits, many
addresses together could hit some waiting computer's code. A computer approved
by its code also sends the account's other phones the new sign-in alert. The provider-side grant it started is never
approved there and expires on its own; the daemon collects its tokens from
`/v1/auth/device/poll` as usual. No migration is needed. An older relay answers
404 and the app falls back to showing the command below.

On a headless host, or to sign in without the app, one command installs the
daemon and signs it in to this deployment; approve it from any device signed in
to the account, or finish the OIDC device grant in a browser (ADR-121):

```bash
curl -fsSL https://rein.spwnd.dev/install.sh | sh -s -- --connect https://connect.example.com
```

`reind up --connect https://connect.example.com` does the same with a daemon
already installed. Building the daemon with
`REIN_DEFAULT_CONNECT_URL=https://connect.example.com` makes that deployment the
default. The approval link `reind up` prints opens `/app/approve` on this
deployment, so it needs the web app served (ADR-098). Or step by step:

```bash
reind login --connect https://connect.example.com --provider orbitid --name workstation
reind serve
reind service install   # run the same daemon as a per-user service instead
reind update            # install a signed release and restart the service
reind pair              # QR for a device, via connect
reind pair --direct     # QR with a LAN/tailnet endpoint and one-time PSK
reind pair --scope approve --scope files   # limit what the new device may do; without --scope it gets everything
```

A pairing also prints an 8-character code (`ABCD-EFGH`) for a device that
cannot scan. It is single use and expires with the QR. Claiming by code is
rate limited per user and per IP (`REIN_CONNECT_RATE_PAIRING_CODE_PER_HOUR`,
default `10`). Pairings carry scopes (`view`, `approve`, `terminal`, `files`,
`admin`), all of them unless `--scope` or Settings limits it (ADR-289); only a device holding `admin`
*on that machine* can create or revoke its pairings (admin on one machine does not carry to
another), and it can grant only the scopes it holds there itself. Renaming and removing the account's devices is
an account action (ADR-100): any app signed in to the account (desktop, phone or browser) may do it
with its own session, whatever its scopes; a daemon still needs `admin` over the device. Removing a
computer's daemon also removes the desktop app that signed it in (`devices.host_machine_id`,
migration `0013_device_computers.sql`), and device lists show the two as one computer. A token
refresh may carry the app's current `device_name` and `platform`; the relay takes them unless a
person renamed the device (`devices.name_set_by_person`; migration `0014` marks names people gave
before the upgrade). A desktop app's refresh also carries the machine its own daemon is signed in
as, so an app and its computer are grouped from the app's next refresh after the upgrade.
Devices signed in to one account reach that account's computers with no
pairing at all (ADR-097). The relay links every signed-in phone, desktop app
and browser to every computer of the account whose daemon says it admits them
(the `account_links` relay hello feature; `machine_devices.origin = 'account'`,
every scope; migration `0025_account_links_full_access.sql` adds `admin` to
older links), and drops those
links when the device signs out, is revoked or its last session expires (the
retention sweep removes them, and an expired session's links are ignored even
before it runs). Each link the relay sends a daemon says when it lapses (the
latest expiry of the device's sessions), and the daemon stops admitting the
device at that time on its own clock, so turning the sweep down or off
(`REIN_CONNECT_RETENTION_SWEEP_SECS=0`) does not keep a signed-out device in.
A pairing claimed with a QR or typed code is never vouched for this way: its
code is compared on both screens. Migration
`0012_account_links.sql` adds the columns and links nothing by itself: each
computer's links appear when its upgraded daemon next connects, and a computer
whose daemon is older keeps the pairing and its code comparison. Daemons admit
these devices without a code comparison, so
**whoever controls the relay or an account can reach that account's
computers**. Run your own relay if that trust must stay with you, or pair over
LAN/Tailscale with `reind pair --direct`.

A pairing still works and still sets the device's scopes on that computer. On
a relay older than account links, every relay-provisioned device is pending
until it is confirmed in Settings → Devices on the host: a code claimed on the
phone must match the short code the host shows, and rejecting it revokes the
key. Apply migration `0005_pairing_scopes.sql` by upgrading the relay: existing
device links keep every scope.

`login` stores connect credentials in the OS keychain, or in an
encrypted `connect-credentials.json` on headless hosts, and registers the
machine's hosts (including WSL distributions). `logout` revokes the session.
While signed in, `serve` keeps the authenticated `/relay` WebSocket open,
publishes presence and mirrors audit records.

`PUT /v1/machines/{id}/addresses` stores the candidates a client should probe:
LAN, tailnet when Tailscale is up, and `relay:<public base URL>` last. The
daemon republishes them on startup, on a new `reind login`, after each relay
reconnect, within about 5 s of a network change, and every minute. Addresses are
metadata; nothing about the relay payload is stored.

The daemon listens on the tailnet address while Tailscale is up, also when
Tailscale starts after rein, and advertises it only while it listens there.
Container and VM networks (Docker, Kubernetes, libvirt, LXD, Hyper-V's own
switches, host-only adapters) are left out of the list unless the machine has
nothing else.

`PUT /v1/machines/{id}/hosts/{host_id}/enabled` with `{ "enabled": false }`
switches one host off for the whole account (ADR-057); any signed-in device of
the owner may call it, a daemon may not, and another account's machine answers
`404`. The switch is kept in `machine_host_settings`, by machine and host name,
so the daemon's regular host reports never reset it. A machine whose main host
is off gets no relay sessions (`host_disabled`), sends no phone alerts and takes
no part in skill sync or peer discovery. Apply migration `0010_host_enabled.sql`
by upgrading the relay: every existing host starts switched on.

### Restoring a daemon backup or downgrading

**Review directly paired devices after restoring a backup.** Direct pairings
in the daemon's `devices.json` take effect on startup without asking the relay.
An older copy can therefore let a device back in even if you removed it after
the backup. Keep the computer isolated from remote clients while you review
the list in Settings → Remote and remove any devices that should no longer
have access.

If a removal could not be saved in `devices.json`, the daemon records it in
`devices.revoked`. Keep both files and their matching `.key` files together.
Older daemons ignore `direct:` lines that remove a direct pairing while the
same key keeps its account link. **Downgrade only once `devices.revoked` is
gone and Settings → Remote shows no pending removal.** If both writes failed,
the removal may be in memory alone. Keep reind running, fix permissions or
free disk space and let it retry. Reopen Settings → Remote to check again.
Never delete the sidecar to force a downgrade. A restored sidecar must be
newer than the last removal. Follow the [recovery instructions](transport.md#pairing-1)
if you cannot confirm that.

## 5. Tests

Hermetic unit and router tests:

```bash
cargo test --workspace
```

Postgres integration tests against the real schema and router (starts `postgres:17` in
Docker and always tears it down with `down -v`):

```bash
./scripts/test-connect.sh
```

OrbitID end-to-end test (needs a running instance and an application; skipped unless
configured):

```bash
REIN_TEST_ORBITID_URL=http://localhost:4000 \
REIN_TEST_OIDC_CLIENT_ID=oa_... \
./scripts/test-connect.sh --orbitid
```

The script uses `docker.exe` when Docker Desktop exposes only the Windows CLI. It feeds
compose through a temporary env file because a Windows `docker.exe` does not inherit WSL
environment variables.

Daemon-side remote access (Postgres, the real relay and OrbitID in Docker, a device grant,
pairing, relay thread creation, direct-to-relay failover and revocation):

```bash
./scripts/test-remote.sh
```

The script starts both stacks on free ports, runs the ignored
`crates/rein-daemon/tests/integration/remote.rs` end-to-end test, and always removes its containers and
volumes with `compose down -v`.

Build and publish the image directly (the release workflow does this for both architectures):

```bash
docker buildx build --platform linux/amd64,linux/arm64 \
  -f deploy/Dockerfile -t ghcr.io/chark1es/rein-connect:<version> --push .
```

## 6. What the relay does not do

- It does not implement Noise or read relay payloads; the daemon and client own that
  (ADR-010).
- It does not host a default issuer or relay; both are configuration (ADR-018, ADR-025).
- It does not accept `form_post` for OrbitID's TS build, and treats RP-initiated logout as
  optional.
- It does not retry `invalid_grant`: the client must authenticate again (ADR-011).
