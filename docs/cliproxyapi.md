# CLIProxyAPI

rein treats [CLIProxyAPI](https://github.com/router-for-me/CLIProxyAPI) ("CPA") as an optional
upstream, not as a harness. A profile stores a proxy root URL, an optional management key and a
list of labelled client access keys. Each harness has its own toggle and chooses which access key
it sends, so Claude Code can route through a proxy on one key, OpenCode on another, while Codex
stays direct.

The integration is specified by [ADR-015](decisions.md#adr-015-cliproxyapi-is-feature-detected-never-version-detected),
[ADR-016](decisions.md#adr-016-secrets-in-os-keychains-envelope-encrypted-in-postgres) and
[ADR-058](decisions.md#adr-058-a-proxy-profile-holds-several-access-keys-each-harness-chooses-one). The
research behind it, including route inventories and source citations, is in
[`docs/research/cliproxyapi.md`](research/cliproxyapi.md).

## Setup

1. Run a reachable CPA listener. The default is `http://127.0.0.1:8317`; a reverse proxy with TLS is
   fine as long as rein can reach `/healthz`.
2. Have these values ready:
   - **client access keys** — one or more entries of `access.api-keys` (or, on the fork,
     `client-keys[].key`), used by harnesses for `/v1` and `/v1beta`. Give each a label ("main",
     "cheap"); labels are unique within a profile (case-insensitive) and at most 64 characters;
   - **management key** (optional) — `remote-management.secret-key` or `MANAGEMENT_PASSWORD`, needed
     for aliases, credential health and the optional v8/usage routes.
3. Add a profile with `AddProxyProfile`, its keys in `access_keys: [{ label, key }]`. The profile
   root may be entered as `https://proxy.example`, `.../v1` or `.../v1beta`; rein normalises it for
   probes and per-harness recipes.
4. Call `TestProxyProfile` to see capabilities and diagnostics. Nothing is inferred from a version
   string: each boolean records that a probe succeeded.
5. Enable routing per harness with `SetProxyHarnessOverride { profile_id, harness, enabled,
   access_key }`. `access_key` names the key by id; without one the harness keeps its current
   choice, and a harness that never chose uses the profile's first key. A routed harness's model
   picker lists the catalogue of its key (`ListHarnessModels`); the catalogue is cached on disk,
   served from cache, and re-read with `refresh: true`.

### Using the same sign-in outside rein

With an access key, turning on a harness under **Settings → Providers** also updates its
files on that computer. This takes effect immediately. **Apply and restart** is for sessions
already running in rein. Restart other tools that cache a sign-in, such as a running Codex
app-server. Tools with their own home folder or managed sign-in keep using that separate account.

| Harness | Files and changes |
|---|---|
| Codex | `~/.codex/auth.json` uses `auth_mode = apikey` and `OPENAI_API_KEY`. rein sets aside the ChatGPT tokens and refresh time. In `~/.codex/config.toml` it selects the built-in `openai` provider, file storage and `openai_base_url` ending in `/v1`. No shell export is needed. |
| Claude Code | `~/.claude/settings.json` under `env` gets `ANTHROPIC_AUTH_TOKEN`, the listener root in `ANTHROPIC_BASE_URL` and gateway model discovery. rein sets aside a conflicting `ANTHROPIC_API_KEY` there. Claude's OAuth file and keychain stay untouched. |
| OpenCode | `~/.local/share/opencode/auth.json` gets a `type: api` entry named `rein-cliproxy`. In `~/.config/opencode/opencode.json` the matching OpenCode 2 provider has the `/v1` endpoint, the key and the models from the selected key's catalogue. Choose a model under **CLIProxyAPI**. If the list is empty, refresh the catalogue in rein. Your other providers and default model stay in place. |

These files contain the **client access key in plain text** while routing is on. Keep them
private and out of synced dotfiles. The management key stays in the daemon's secret store.
The daemon respects `CODEX_HOME`, `CLAUDE_CONFIG_DIR`, `XDG_DATA_HOME` and `XDG_CONFIG_HOME`.
rein trims these values, expands a leading `~` and resolves relative paths from the daemon’s
working directory. Windows and each WSL computer use their own home and settings.
Home and harness directories may be links. The files themselves must be regular files.
OpenCode needs plain JSON in `opencode.json`. rein cannot safely rewrite comments, trailing
commas or `opencode.jsonc`, so it leaves those files alone and reports the problem.
If you add `opencode.jsonc` later, turning off routing still restores the plain JSON file
and leaves the new file alone.

**To undo it**, turn off the harness on every profile that routes it. Removing a profile
also works. Turning off a fallback leaves the active profile’s files alone. Turning off
the active profile normally switches the files to the next enabled profile’s key and endpoint.
With no remaining route, rein restores the fields it changed. A file rein created goes
away if it has no other settings. A file you removed stays absent. Unrelated edits,
including a timeout in the OpenCode provider’s `settings`, stay in place.

If you sign in again in a terminal or edit a routing field, rein leaves the harness files
alone on restart. Trying to reapply that route reports which harness changed outside rein.
Turn routing off to keep your edits. For Codex and Claude Code, rein restores the sign-in
and endpoint together. If you changed either one, rein removes its remaining proxy settings
and leaves the previous sign-in in a retired backup for manual recovery. For example, if
you changed just the gateway, rein keeps that gateway and leaves the old key out of the
file. The toggle response and daemon log say why rein skipped the restore.

If your edits prevent a fallback from taking over, that profile still routes sessions inside
rein. File updates stay paused across restarts to protect your edits. Turn off routing for
that harness on every profile, then enable the one you want to use. rein also preserves
external edits to the OpenCode model list. A failed file refresh does not stop other tools
in rein from reading the catalogue.

Each original is kept in an owner-only `<data-dir>/proxy/<harness>-original.json` backup
until restoration succeeds. Retired copies live beside it in `<harness>-retired-<digest>.json`.
They contain the original files in `originals`, in the same order as `paths`, and the reason
for retirement in `retired_reason`. Treat backups as credentials. To recover manually, turn
routing off and check the saved endpoint and sign-in together before restoring them.
If a harness folder changes, switch back to the old folder before turning routing off to
restore the original there. If you turn it off with the new folder selected, rein leaves
both folders alone, logs a warning and retires the original for manual recovery. The old
folder may still contain the proxy key.

If a file is unreadable, malformed or a link, the change fails and names the harness.
Fix the file or its permissions and try again. A settings change affecting several harnesses
checks all affected files before writing any. If a write fails, rein rolls back the change.

**Exceptions.** Without a client key, rein keeps routing local to the sessions it launches.
[Antigravity's Gemini backend](https://antigravity.google/docs/gemini-api/) takes the key
and gateway from the process environment. Its settings file can select the backend but cannot
supply the key. rein leaves its Google sign-in and settings alone. The Antigravity recipe
remains unverified, and a separately managed Antigravity instance still needs its own setup.

### Where the data lives

| Data | Location |
|---|---|
| Profile metadata (id, label, root URL, default flag, toggles), in the layout older daemons read and write | `<data-dir>/proxy/proxy-profiles.json`, `0600` |
| Access keys (ids, labels, order, the per-profile id counter) and the key each harness chose | `<data-dir>/proxy/proxy-access-keys.json`, `0600` |
| Management and client access keys | OS keychain, `service = dev.rein.proxy` |
| Keys on headless hosts | `<data-dir>/proxy/secrets/*.secret`, ChaCha20-Poly1305, `0600` sibling key |

Keys never enter the metadata file, a log line or a response. Requests that create or update a
profile carry plaintext keys **into** the daemon; every profile that leaves the daemon exposes only
`has_management_key` / `has_api_key` and `access_keys: [{ id, label }]`. The secret store falls
back to the encrypted file when no credential store is available, and a broken keychain does not
brick a headless host.

Each access key's secret is stored under its own name, `proxy/<profile>/api-key/<key-id>`, except
`k0`, which keeps the name the single key had before access keys (`proxy/<profile>/api-key`). A
metadata file written before access keys is migrated when the daemon opens it: a profile with that
secret gets one key, `k0`, labelled "Default", and nothing is re-encrypted. A key added to a
profile with no keys is always `k0`, so its secret has the name an older daemon reads; every other
key's id comes from a per-profile counter and is never reused.

Keys live in their own file so a downgrade cannot lose them: an older daemon reads and rewrites
`proxy-profiles.json` but never touches `proxy-access-keys.json`. Both are written atomically (a
private temp file, then a rename). When the daemon opens them it reconciles what an older daemon
may have changed in between:

- a profile the older daemon removed loses its key-file entry, and the secrets of its keys other
  than `k0` are deleted (the older daemon already deleted `api-key`);
- a profile the older daemon added has no entry, so it is migrated like any profile from before
  access keys;
- `k0` follows the `api-key` secret: it is dropped only when the secret store says the secret is
  gone (a store that cannot be read, such as a locked keychain, keeps it), and it comes back, first
  in the list and under a label that does not clash, when the secret is there but the key is not.
  A key removed in rein whose secret the store refused to delete is listed under
  `pending_deletes` in the key file, with a SHA-256 digest of that secret (never the secret), and
  each start retries the delete. While `k0` is pending it does not come back. A secret whose
  digest differs was stored since (an older daemon setting a new `api-key` after a downgrade): it
  is kept, and `k0` follows it as above;
- a harness choice that names a key that no longer exists reads as the first key;
- a missing `proxy-profiles.json` (deleted to reset, or not yet restored from a backup) proves
  nothing was removed: no secret is deleted, the key-file entries are kept aside as `detached`,
  new profiles get ids past them, and a profile file that names one of them again (a restored
  backup) gets its keys back.

Profile ids come from `next_id`, which every daemon version only increments, so a removed
profile's entry can never be mistaken for a new profile with the same id. A profile file from an
earlier build of this feature that kept keys inside itself is read once and its keys move to the
key file.

### Protocol surface

| Request | Response |
|---|---|
| `ListProxyProfiles` | `ProxyProfiles { profiles }` |
| `AddProxyProfile { profile }` | `ProxyProfile { profile }` |
| `UpdateProxyProfile { profile_id, patch }` | `ProxyProfile { profile }` |
| `RemoveProxyProfile { profile_id }` | `Ack` |
| `TestProxyProfile { profile_id }` | `ProxyTested { report }` |
| `ListProxyModels { profile_id, refresh, access_key? }` | `ProxyModels { catalog }` |
| `SetProxyHarnessOverride { profile_id, harness, enabled, access_key? }` | `ProxyProfile { profile }` |
| `ListProxyLimits { profile_id }` | `ProxyLimits { limits }` |
| `GetAccountLimits { refresh }` (every profile, with the local CLIs) | `AccountLimits { report }` — see [Account limits](#account-limits) |
| `PickProxyFailover { profile_id, current_model, policy, access_key? }` | `ProxyFailover { choice }` |

Access keys:

- `ProxyProfileDraft.access_keys` lists the new profile's keys. The older `api_key` still works and
  becomes one key labelled "Default". A client may send both when `api_key` is the first key's
  value, so a daemon from before access keys (which ignores the list) keeps that key; any other
  `api_key` beside the list is rejected. Settings sends both.
- The new response fields (`access_keys`, a toggle's `access_key`, a catalogue's `access_key`) are
  optional in the TypeScript bindings: a daemon from before access keys does not send them, and
  Settings then shows the profile's single key as before.
- `ProxyProfilePatch` gains `add_access_keys: [{ label, key }]`, `update_access_keys: [{ id,
  label?, key? }]` and `remove_access_keys: [id]`. `api_key` replaces the first key's secret (or
  adds a "Default" key to a profile with none) and `clear_api_key` removes the first key, so an
  older client edits the key it knows. The daemon validates the whole patch first: an unknown id,
  a blank or duplicate label, or a blank key rejects it and nothing changes.
- Removing a key sends every harness toggle that used it back to the first key. Settings asks
  before it removes one.
- Each `ProxyAccessKey` carries `has_secret`: `false` when no secret is stored for it or the secret
  store could not read it, which Settings shows instead of "stored on <host>".
- `ProxyHarnessOverride.access_key` is the toggle's choice (`null` = the first key), and
  `ProxyModelCatalog.access_key` says which key a catalogue was read with, as does
  `HarnessModelSource::Proxy.access_key` on a routed harness's model list.
- To change only a harness's key, resend its current `enabled` with the new `access_key`.
- Every new field has a serde default, so older clients and older daemons interoperate.

Changes are also broadcast as ephemeral `ServerFrame::ProxyEvent` frames (`profiles_changed`,
`profile_tested`, `models_changed`, `limits_changed`). They are daemon-global, carry no sequence
number and are outside the durable thread log; a reconnecting client re-reads the profile list.

## Capability detection

`TestProxyProfile` runs the sequence below and caches the result for five minutes. A failed model or
limits read drops the cache, so a restarted proxy or a flipped management flag is noticed on the next
call. Writes invalidate the affected profile immediately.

```
HEAD /healthz                         -> reachable
GET  /v0/management/debug             -> disabled | needs_key | available, plus X-CPA-* headers
GET  /v0/management/debug  (no key)   -> open; sent only after a key worked, or when none is stored
GET  /v0/management/usage-queue?count=0 -> usage_queue
GET  /v0/management/usage             -> legacy_usage
GET  /v8/management/config            -> v8_config, v8_etag
GET  /v8/management/performance       -> performance
POST /v8/management/credentials/verify-> credentials_verify
GET  /v0/management/auth-files        -> cooldowns
GET  /v0/management/quota/providers   -> quota_providers
GET  /v1/models                       -> openai_models, fork_model_enrichment   (per access key)
GET  /v1/models  + Anthropic-Version  -> claude_models                          (per access key)
GET  /v1beta/models                   -> gemini_models                          (per access key)
```

The steps up to the first management answer run one at a time; everything after it runs at once, so a
slow proxy costs a few round trips rather than one per route. Two rules shape the order:

- **A wrong management key is sent once.** CLIProxyAPI locks an address out of its management API for
  30 minutes after five refused requests, counts a request without a key as refused, and clears the
  count on a request with the right key. So the key is checked first, and nothing else is asked when
  it is refused. rein then remembers the refusal: credential health, account limits, model aliases
  and performance leave the key alone until the profile is edited, a probe succeeds, or three hours
  and a quarter pass (the proxy forgets an address after two quiet hours). A probe always asks.
- **Probing takes no usage records.** Reading the usage queue removes what it returns, so the probe
  asks for a count of zero: CLIProxyAPI answers 400, which proves the route is there.

A profile edited while its probe runs is probed again, so a report never describes an address or key
the profile no longer has. The app probes by itself after a profile is added or its address or a key
changes, not when Settings is opened: without a stored key each probe costs one of the five tries.

The three client-route probes run once per access key (once keyless when the profile has none).
A model-shape boolean is true when any key read it. A key the proxy rejects is reported as
`client_key_rejected` naming the key by its label, and a key that lists no models as
`client_key_no_models`. That one blames the key only when the management config shows a
`client-keys` allowlist for it; otherwise it says the proxy lists no models for the key, which is
what an upstream proxy with nothing configured does.

A 404 only means "absent" once the management check established that management routes are
registered at all; otherwise "disabled" and "route missing" are indistinguishable. The `X-CPA-*`
headers are informational — rein records them but never uses them to decide a feature.

### Upstream vs. fork

| Capability | Probe | Upstream `v8.0.69` | Fork (target) |
|---|---|---|---|
| Health | `HEAD /healthz` | yes | yes |
| Management routes registered | `/v0/management/debug` → anything but 404 | when configured | when configured |
| Build headers | `X-CPA-VERSION`, `X-CPA-COMMIT`, `X-CPA-SUPPORT-PLUGIN` | yes | yes |
| Legacy usage | `/v0/management/usage` | 404 since 6.10 | 404 |
| Usage queue | `/v0/management/usage-queue` | yes (≥ 6.10.8) | yes |
| v8 config + ETag | `/v8/management/config` | yes (≥ 8.0.0) | yes |
| Fork performance API | `/v8/management/performance` | **no (404)** | **yes** |
| Credentials verify | `POST /v8/management/credentials/verify` | **yes** | **no (404)** |
| Credential cooldowns | `/v0/management/auth-files` | when supported | yes |
| Quota providers | `/v0/management/quota/providers` | plugin-dependent | plugin-dependent |
| OpenAI model shape | `/v1/models` without an identifying header | yes | yes |
| Claude model shape | `/v1/models` + `Anthropic-Version` | yes | yes |
| Gemini model shape | `/v1beta/models` | yes | yes |
| Forge enrichment | `max_output_length`, `reasoning_parameters` | no | **yes** (registry-dependent) |
| Per-key model allowlists | `client-keys[].models` in the management config; `/v1/models` filtered per calling key | no (keys are unrestricted) | **yes** |

The fork is based on an older tag than upstream, so "newer version means more features" is false in
practice. This is why the table is a list of probes rather than a version range.

## Per-harness overrides

In sessions that rein starts, every recipe is also applied through `SessionSpec.env_overrides`; keys ride the child environment, never
`argv`. The recipe is added to what the session already carries, never in its place: rein's own
variables (the session's MCP token `REIN_MCP_AUTH_TOKEN` / `REIN_MCP_BEARER_TOKEN` and the Claude
permission keys) always keep rein's value, so a routed session still reaches rein's tools.

| Harness | Env / config | Base URL | Status |
|---|---|---|---|
| Claude Code | `ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_MODEL`, `ANTHROPIC_SMALL_FAST_MODEL`, `CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1` | root, **no** `/v1` (Claude appends `/v1/messages`) | verified |
| Codex CLI | `REIN_CODEX_MODEL_PROVIDER`, `REIN_CODEX_BASE_URL`, `REIN_CODEX_WIRE_API=responses`, `REIN_CODEX_API_KEY_ENV=CLIPROXY_API_KEY`, plus the key under `CLIPROXY_API_KEY` | root + `/v1` (Codex appends `/responses`) | verified |
| OpenCode | `REIN_OPENCODE_BASE_URL`, `REIN_OPENCODE_API_KEY`, `REIN_OPENCODE_PROVIDER`, `REIN_OPENCODE_PACKAGE=@ai-sdk/openai-compatible`, `REIN_OPENCODE_MODELS`; the adapter generates `OPENCODE_CONFIG_CONTENT` | root + `/v1` | verified |
| Antigravity | `GOOGLE_GEMINI_BASE_URL`, `GEMINI_API_KEY`, `GEMINI_MODEL` | root | **unverified** — the path `agy` appends is not confirmed |

Notes:

- The model the child asks for is the proxy catalogue id; a `provider/model` prefix is added only
  for OpenCode's generated config and stripped from the upstream id.
- There is no toggle default model. A thread whose model is literally `default` sets no model
  variable, so the harness uses its own configuration; a blank model is rejected.
- The profile's default flag wins when its toggle is on; otherwise the first profile (in creation
  order) with that harness enabled is used, so different harnesses can route through different
  proxies.
- The key in each recipe (`ANTHROPIC_AUTH_TOKEN`, `CLIPROXY_API_KEY`, `REIN_OPENCODE_API_KEY`,
  `GEMINI_API_KEY`) is the one the harness's toggle chose. The settings preview redacts it the same
  way whichever key it is.
- A subagent routed through the proxy shows its credential as "CLIProxyAPI: home", with the key's
  label when the profile has more than one ("CLIProxyAPI: home · cheap").
- Live verification of the Claude Code recipe is an ignored test:

  ```bash
  REIN_LIVE_CPA_BASE_URL=https://proxy.example \
  REIN_LIVE_CPA_API_KEY=... \
    cargo test -p rein-proxy --test live -- --ignored --nocapture
  ```

  It detects capabilities, lists the catalogue, runs one real Claude Code turn with
  `Reply with exactly: pong`, and asserts the exact reply. Set `REIN_LIVE_CPA_MANAGEMENT_KEY` to
  exercise management routes and `REIN_LIVE_CPA_MODEL` to choose a model.

## Model catalogue

`/v1/models` answers three different shapes depending on request headers, so `ListProxyModels` asks
twice — once without an identifying header for OpenAI and once with `Anthropic-Version` for Claude —
and separately calls `/v1beta/models` for Gemini. Entries are merged by id and carry their source.

A catalogue belongs to one access key: it is read with that key, cached per profile and key, and
`ListProxyModels` names the key (the first when `access_key` is left out). On the fork, `/v1/models`
lists only what the calling key may use. Renaming a profile keeps its catalogue. Changing the
endpoint or replacing the selected key drops its old models, including in OpenCode. Refresh
the catalogue to populate the new route. If the cache is missing on restart, rein keeps the
OpenCode models for an unchanged endpoint and key.

When a management key is available, aliases are merged from `oauth.model-alias`,
`openai-compatibility[].models` and `api-keys.<provider>[].models`. The management config is read
only for ids, display names and the matching `client-keys` entry; its secret values are never
copied into the catalogue. If the config has a `client-keys` entry for the catalogue's key with a
non-empty `models` list, an alias is merged only when that list admits the alias id, matched with
the fork's own rules (`internal/clientkeys/policy.go`: case-insensitive `*`/`?` globs, also tried
without a `(level)` thinking suffix, a `models/` prefix or a provider prefix). A key with no entry
(an upstream `access.api-keys` key) is unrestricted, as the fork treats it.

The three model reads run concurrently, and so do the management-config reads. The last catalogue
per profile and key is kept in `proxy-models.json` next to the profile store and served from
memory, so a picker never waits on the network: `ListProxyModels` answers from that copy and
re-reads the proxy only with `refresh: true` (Settings' Refresh, and after Probe). Two readers of
one key share a single read. Editing or removing a profile drops all its copies, and a read that
overlapped the edit is retried against the new settings instead of being cached. A
`proxy-models.json` from before access keys is still read: each profile's catalogue becomes its
first key's, which is the key it was read with. The catalogue has no default entry: a
routed harness's picker starts on its first model (see [models.md](models.md)).

## Credential health and failover

CPA has no server-side per-key rate limiting. The durable signal is per-credential **cooldowns**,
optionally scoped to a model, read from `/v0/management/auth-files` and exposed as
`ListProxyLimits`. Without a management key the response is `available: false` with a note, not an
error.

A Claude Code turn that a cooldown refuses (`API Error: Request rejected (429) · All credentials
for model … are cooling down (reset after 1h2m3s)`) is a usage limit, not a plain error: the thread
pauses and resumes once the reset passes, like a limit Anthropic reports. Any other 429 is a limit
too; a `Retry-After` in its text sets the reset, and without one the thread pauses with no
automatic resume.

`PickProxyFailover` is a pure selection over the current catalogue and cooldown snapshot. When a
session fails over, the candidates come from the catalogue of the key its harness uses.
`PickProxyFailover` takes that key as `access_key`; without it (an older client) it reads the
profile's first key. `ListProxyModels`, `PickProxyFailover` and `SetProxyHarnessOverride` all
reject a key the profile does not have.

| Strategy | Choice |
|---|---|
| `same_family_first` (default) | a model from the same vendor family that is not cooling down, else any eligible model |
| `account_first` | a model for which a non-disabled credential has no active cooldown |
| `any_model` | the first eligible model |

The `exclude` list is honoured, and a model with an active cooldown is never chosen. The selection
is advisory: CPA retries across credentials itself, and rein uses the choice to decide what to send
on the next turn.

## Account limits

The Usage page's **Limits** view (ADR-064) shows how much is left on every credential a profile
holds. `GetAccountLimits` returns one source per profile beside the local CLIs' own accounts; the
reader is `rein_proxy::read_account_limits`, and `ProxyService::account_limits` reads one profile.

| Step | Route | Notes |
|---|---|---|
| List credentials | `GET /v0/management/auth-files`, else `GET /v8/management/credentials` | 401/403 → `management_key_rejected`; 404 on both → `unsupported` (management off or too old); unreachable or 5xx → `unreachable` |
| Codex | `POST …/api-call` → `GET https://chatgpt.com/backend-api/wham/usage` (+ `…/wham/rate-limit-reset-credits` beside it, 5 s, optional) | `OpenAI-Beta: codex-1`, `Originator: Codex Desktop`, `Chatgpt-Account-Id` from `id_token` |
| Claude | `POST …/api-call` → `GET https://api.anthropic.com/api/oauth/usage` | `anthropic-beta: oauth-2025-04-20` and a `claude-code/<version>` user agent (it answers 429 without one) |
| Antigravity | `POST …/api-call` → `POST …/v1internal:retrieveUserQuotaSummary` on the daily and the prod Cloud Code host at once, else `…:fetchAvailableModels` | body `{project}` when the credential has a `project_id`, else `{}`; buckets merged with the daily host winning and mapped like the local Antigravity read (ADR-065); every credential also asks `GET https://www.googleapis.com/oauth2/v2/userinfo` for its identity (the Google account, over any listed email, kept as an alias), beside the quota read and whichever path answers, on its own 5 s budget |
| Quota plugin or probe | `POST /v0/management/quota/fetch {auth_index}`, else `POST /v8/management/plugins/{quota_plugin_id}/quota` | buckets become windows; summary metrics only when there are no buckets (a `<key>_used`/`<key>_limit` pair is one credit window); 501 → `unsupported` |
| Fallback | `quota.signals` on the credential | Codex `X-Codex-{Primary,Secondary}-{Used-Percent,Window-Minutes,Reset-At,Reset-After-Seconds}`, `X-Codex-Plan-Type`; Claude `Anthropic-Ratelimit-Unified-{5h,7d}-{Utilization,Reset}` (0–1). Windows are `observed` with the snapshot's `observed_at` |

`api-call` tries `/v0/management/api-call`, then `/v8/management/requests/api-call` on a 404, and
keeps whichever answered for the rest of the read; with neither, accounts fall back to the
signals. Account states: `ok`, `disabled` (listed, never probed), `error` (the live read failed and
no signals were seen; `detail` names the HTTP status), `unsupported` (a provider with no read and
no plugin). `cooling_until` is the latest active `cooldowns[].retry_at`.

Provider replies may contain tokens: only the fields above are parsed, nothing is logged, and a
failure is described by its HTTP status. Every management request of one profile read (the
listing, quota reads, plugins, reset credits and `userinfo`) shares four slots, a waiting quota
request taking the next free slot before any optional one. Each call has 15 s and ends by the
profile's 25 s deadline, so whatever usable windows arrived before it are kept (one Cloud Code
host's quota survives the other overrunning). A rejected management key on an account's live read
is coded `key_rejected` and a credential past the first 200 `too_many_accounts`; the daemon never
retries either. The daemon caches each profile's read for 60 s, shares one read between concurrent
requests and lets `refresh` read again at most every 10 s. Profile edits and routing toggles wait
for a limits publication in progress (at most one Connect push), and a publication is checked
against the profiles and routing as they are under that hold (ADR-065).

Each account carries an `identity` (ADR-065): its email hashed with the provider family (and the
ChatGPT workspace for Codex), or Antigravity's Google account id, so an account also signed in
locally, or read through another machine's profile, is listed once. A profile on a remote
(non-loopback) endpoint gets a `hub` key, a hash of that endpoint; two machines' profiles with the
same hub are shown as one source. Loopback, `.localhost` and wildcard endpoints are machine-local.

Not verified against a live upstream build: whether upstream v8.1.x still answers v0
`quota/fetch` and exposes `quota.signals`; the reader handles both answers.

## Diagnostic codes

`ProxyTestReport.diagnostics` is ordered error, warning, info. Codes include
`connection_refused`, `name_not_found`, `tls_failed`, `timed_out` and `unreachable` (nothing
answered, and why), `not_a_proxy` (something else answers there), `unhealthy`, `management_disabled`,
`management_local_only` (`remote-management.allow-remote` is off), `management_key_missing`,
`management_open`, `management_key_rejected`, `management_locked_out` (with the time left), `client_key_rejected` (names the access key's label),
`client_key_no_models`, `client_key_unreadable` and `client_key_missing` (a key whose secret could
not be read, or is not stored, on the host; such a key is reported, not probed without a key),
`client_route_absent`, `models_unreachable` and `management_basic`. Messages and hints never contain a key.
