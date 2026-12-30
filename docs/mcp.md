# MCP hub

rein runs exactly one MCP hub per daemon and injects it into every harness session as the single
entry `rein` (ADR-006). This document describes the loopback streamable-HTTP
endpoint, per-session tokens, upstream transports, native-config import, cross-machine sharing and
the security boundaries around secrets. The design is recorded in
[ADR-036](decisions.md#adr-036-mcp-is-implemented-in-tree-with-server__tool-names-and-deterministic-collisions)
and [ADR-037](decisions.md#adr-037-mcp-configuration-and-secrets-live-apart-sharing-is-owner-executed).

## Manage servers in Settings

Open **Settings → Tools → MCP servers**. **Add** and **Import** are at the top of the server
list. On a phone, use the plus to add a server or the arrow to import one. After you add or
import a server, its row opens and scrolls into view. If you import several, the first selected
server in the list opens. With nine or more servers, type part of a name in **Search servers**
to filter the list.

Each row shows the transport, status and tool count. A shared server also names the computer
it runs on. The row switch controls the server on the current computer. Open the row to see
the full command or URL, where credentials are stored and which harnesses use the server.
**Where it runs** groups the switches by computer. The harness switches dim when the server
is off on this computer. You can still change them, and turning the server back on keeps
your choices. On a keyboard, press Enter on the row to open it and Escape inside it to close
it and return focus to the row.

**View tools** lists tools inline and can start the server. **Test** opens the same list with an
arguments field. Choose a tool, enter JSON and press **Test call** to run it with your own
permissions. Saving an edit closes the tool list and clears the arguments and result. Open
**Test** again to load the updated list and choose a tool. You can also share a local server
or remove it from the expanded row. Removing a server or revoking a share asks for confirmation.

### Adding and editing never lose a server

**Add** only adds: if a server already has that name, rein says so and changes nothing, so a
second Add never replaces a server's command, URL or credentials. **Edit** saves only what you
changed in the form, for the server you opened:

- If the server is removed somewhere else (another window, your phone, sync from another computer)
  while the editor is open, the editor says it no longer exists and **Save** stays off. It is
  never brought back, even if a server with the same name is added later: that is another server.
- If it is renamed or given another command, URL or credential somewhere else, the editor says it
  changed and **Save** stays off until you choose **Reload**, which fills the form with that
  version. Nothing you did not change is sent, so a harness or computer switch flipped elsewhere is
  never switched back by a save.
- Changing the name renames the server. It keeps its credentials, shares and switches, the old name
  is gone, and sync carries it to your other computers as a rename. A name another server has is
  refused.

A computer running an older rein only knows the old save. There rein reads the list again before
saving and refuses a save to a server that is gone or changed, and the name is read-only, because
that rein would copy the server under the new name without its credentials.

### Signing in to a server

Some hosted servers want you to sign in instead of taking a token. When one refuses rein, its row says
**Needs sign-in** and opens on a card with a **Sign in** button (ADR-265):

1. **Sign in** asks the server where to sign in and shows that site's name. Check it, then press **Open
   sign-in page**, or **Copy link** to use another browser.
2. Approve rein there.
3. A browser on the computer the server runs on finishes by itself, and the server starts. On a phone or
   another computer the last page does not load, because its address belongs to that first computer
   (`http://127.0.0.1:…`). Copy the whole address from the browser's address bar, paste it into the card
   and press **Finish**. If your phone reloaded rein meanwhile, **Paste address** opens the field again.

A sign-in waits ten minutes, and starting another ends it. If you declined it in the browser, or the link
ran out, press **Start again**. rein renews it by itself. If the server stops
accepting it, the row asks again. **Sign out** in the row forgets it on this computer; to end it on the
server's side too, remove rein in that service's settings. If the keychain is locked, rein says that you are
still signed in: unlock it and sign out again.

- Every computer signs in for itself, also for a synced server. A shared server is signed in to on the
  computer that runs it, and the computers it is shared with need nothing.
- A server with an `Authorization` header uses that header and is never offered a sign-in.
- The server's URL must be `https://`, or be on this computer.
- Some services do not let apps register themselves. rein says so; create a token in that service's
  settings and add it as an `Authorization` header instead.

## The endpoint

- `POST /mcp` implements MCP revision `2025-06-18` (with `2025-03-26` and `2024-11-05` accepted for
  older harnesses). It speaks JSON-RPC in, JSON-RPC out; one message per request, as the 2025-11-25
  transport specifies, and notifications get `202 Accepted`. A batch is refused.
- A request whose `Origin` is another site, or whose `Host` is not a loopback name, is refused: the
  endpoint carries a bearer token and must not answer a page that reached it by rebinding.
- `GET /mcp` returns `405`: the hub does not open a server-initiated stream, so a daemon restart
  only invalidates tokens rather than streams.
- `DELETE /mcp` revokes the caller's token.
- `initialize` binds the token to an `Mcp-Session-Id`; later requests may present it and a mismatch
  is `404`.
- The hub advertises tools, resources and prompts, with `listChanged` notifications for each.

The endpoint URL (`http://127.0.0.1:<port>/mcp`) and the bearer token are passed to the harness by
the adapter:

| Harness | Delivery |
| --- | --- |
| Claude Code | `--mcp-config <0600 tempfile> --strict-mcp-config`, server name `rein` (see below) |
| Codex | per-thread `mcp_servers.rein` config with `http_headers.Authorization` |
| OpenCode | `PUT /api/experimental/mcp/rein` management API |
| Antigravity | ACP `mcpServers` over HTTP when advertised, `mcp-remote` stdio otherwise |

The token never appears in argv. It is minted per thread (`rein_mcp_` prefix), stored only as a
BLAKE3 digest, and revoked when the thread's session ends. It expires after 24 hours without use:
each call it authorizes and each turn rein hands the session starts the 24 hours again, so an agent
that works for days keeps its tools while a forgotten token still lapses (ADR-224).

## Scopes

Every token carries an `McpScope`:

- `harness` — which adapter owns the session, and therefore which per-harness enable switches
  apply;
- `machine` — the host whose per-machine enable switches apply;
- `thread_id` — attribution for events and audit;
- optional `allowed_servers` and `allowed_tools` — a narrower view than the enable matrix;
- `caller` — harness, local client or remote machine.

`tools/list`, `tools/call`, `resources/*` and `prompts/*` all apply the same scope. A tool that is
filtered out of `tools/list` cannot be called.

## Namespacing

Model-visible names are `server__tool`. Server names are lowercased and may not contain `__`;
`rein` is reserved for the hub's own tools. If two servers expose the same base name, the second is
allocated `_2`, then `_3`, deterministically by sorted server namespace. rein's own tools share the
same namespace, so a user server called `rein` is rejected rather than shadowing `rein__echo`.

Resources are namespaced by wrapping the original URI:
`rein-resource://<server>/<hex(original)>`. Prompt names are `server__prompt`. Both are unwrapped
before the upstream call.

## Upstreams

The registry persists stdio, streamable-HTTP and legacy HTTP+SSE servers in `mcp.db`:

- **stdio** — command, args, cwd and environment. The child is started lazily on first use and
  its stderr is drained. It runs in a tree of its own, so stopping it also stops what it started
  (`npx` starts `node`, `uvx` starts `python`; a `docker run` CLI stops its container only if the
  container exits within the grace, otherwise the container keeps running under `dockerd`): on
  Unix the child leads a
  new process group, and a stop sends the group SIGTERM, waits up to 2 s, then sends SIGKILL to
  what is left; it is also written in the agent ledger with a launch marker, so a daemon that
  starts after a crash ends a server the crashed one left running (ADR-202). On Windows the child
  runs in a job object that ends every process in it on a stop or when the daemon exits.
- **streamable HTTP** — `POST` with `Accept: application/json, text/event-stream`; both plain JSON
  and SSE responses are decoded, and an SSE response returns as soon as the answer arrives even if
  the server keeps the stream open; `Mcp-Session-Id` and `MCP-Protocol-Version` are handled. A
  server that forgot the session (HTTP 404, often after a redeploy) gets a new session and the call
  is sent again once, as the spec asks.
- **legacy SSE** — one `GET` stream plus the announced message endpoint. The endpoint must be on
  the stream's own origin (scheme, host and port); one on another origin fails the connect, as in
  the official MCP SDK, because every message carries the server's configured headers.

Both HTTP transports follow a redirect only while it stays on the same origin. A redirect to
another host stops with an error naming that host, so a configured header such as `X-API-Key`
never reaches it; update the server's URL if it really moved (ADR-231).

A server that answers 401 may want a sign-in (ADR-265). rein follows the MCP authorization
specification of 2026-07-28 (`crates/rein-mcp/src/oauth.rs`):

- **Discovery.** The `resource_metadata` address of the `WWW-Authenticate` header, or else the well-known
  ones, gives the protected-resource metadata, which must be about this server. The authorization
  server's metadata is read from the RFC 8414 and OpenID places, must state exactly the issuer it was
  looked up by, and must offer PKCE with `S256`. A server without resource metadata is taken as its own
  authorization server, as in MCP 2025-03-26.
- **Registration and scopes.** Each sign-in registers rein as a native client (RFC 7591). It asks for the
  scopes the 401 named, or else the ones the metadata lists. A call refused with `insufficient_scope`
  makes the row ask for a sign-in that adds the missing scope.
- **The answer.** `state` must match, and `iss` is checked before the code is sent or an error shown.
- **Addresses are untrusted.** Everything a server names must be `https` and may be only as near as the
  server itself: one on the internet cannot send rein to an address in your network or on your computer,
  also when a name resolves to one. Link-local and other special addresses are always refused, and no
  redirect is followed.
- **Proxies.** `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY` and `NO_PROXY` apply to a sign-in as to every request,
  and the proxy may be given by name and be anywhere. Behind one, a server with a name counts as being on
  the internet. For a self-hosted server in your network, add it to `NO_PROXY`.
- **Tokens** go only where the server's configured headers go, are cut out of its answers and errors, and
  are renewed about a minute before they expire. One renewal runs at a time, survives the call that
  started it, and is saved before it is used. After a 401 the token is renewed and the request sent once
  more.

Shared behaviour:

- lazy start and capability caching;
- a server that went away (a stdio child exited, a legacy stream ended) is started again on its
  next use; a call that fails because its connection closed marks the server failed, and the health tick
  counts a broken connection or an unanswered ping as unhealthy (a JSON-RPC error still counts as
  an answer, since some servers do not implement `ping`);
- health ticks and restart with exponential backoff (500 ms doubling to 30 s); a handshake alone
  does not reset the count: a connection that closes before it answers a ping or a call, or stays
  up 60 s, counts as a failed start, so a server that exits right after starting is given up on in
  the background after five starts;
- `notifications/tools/list_changed`, `resources/list_changed` and `prompts/list_changed`
  invalidate the cache and are forwarded to sessions;
- request and tool-call timeouts, plus output caps that cut on UTF-8 boundaries;
- cancellation via `notifications/cancelled`: a Stop, or a call that runs out of time, tells the
  server to stop working on it;
- upstream errors are redacted before they reach a view or a log line.

The manager keeps one status per server (`stopped`, `starting`, `running`, `error`) with a cached
tool count and the last redacted error. Status and tool-call events are forwarded to protocol
clients subscribed to `Topic::Mcp` as the transient `McpServerStatus` and `McpToolCalled` events.

## Native configuration import

`Import` reads each harness's own files and returns a preview instead of writing:

| Harness | Files |
| --- | --- |
| Claude Code | `~/.claude.json` (your servers, and the ones added for `<workspace>`), `<workspace>/.mcp.json` |
| Codex | `~/.codex/config.toml`, `[mcp_servers]` |
| OpenCode | `~/.config/opencode/opencode.json`, `<workspace>/opencode.json` |
| Antigravity | `~/.gemini/config/mcp_config.json` |

The preview separates entries that can be imported from conflicts (same name, different
configuration). `ApplyImport` writes only the non-conflicting candidates: the ones listed in
its optional `names`, or every one when `names` is absent. A preview says `selective: true` when
its daemon honours `names`; an older daemon omits it and ignores `names`, so the client imports a
subset from it one name at a time with `ResolveConflict { UseTheirs }`. A conflict needs an
explicit `ResolveConflict` with one of `KeepMine`, `UseTheirs`, `Rename { name }` or `Skip`;
`Rename` is refused when the new name is already taken, checked under the hub's edit lock.
Imported secret values are moved into the secret store; the registry keeps references.

`CLAUDE_CONFIG_DIR` and `CODEX_HOME` in the daemon's environment move the first two, as they do for
the harnesses themselves.

What an entry says beyond its command or URL is kept (ADR-254):

- **Off stays off.** `enabled: false` or `disabled: true` imports the server with its switch for this
  computer off. When both are written, `enabled` counts. For Claude Code that is what you switched off
  in `/mcp` for the project (`disabledMcpServers` in `.claude.json`) and a `.mcp.json` server you turned
  down (`disabledMcpjsonServers` in a settings file).
- **Variables are read once, at import, from the daemon's environment.** That covers Codex's
  `bearer_token_env_var`, `env_http_headers` and `env_vars`, `${NAME}` and `${NAME:-default}` in
  Claude Code's environment and headers, and `{env:NAME}` in OpenCode's. A daemon started as a
  service may not have what your shell has. A variable that is not set is left out, never stored as
  the text of its reference, and the server says which one is missing until it connects or you edit
  it. For `bearer_token_env_var` and `env_http_headers` it names the setting, in case a token was
  written there instead of a variable's name; after a daemon restart only the server's own error is left. References in a command, an
  argument or a URL are kept as written, because those are not secret and are shown to clients.
- **WebSocket servers are not offered.** rein has no transport for them. The preview names them
  (`skipped`), and so does the daemon log.
- **The preview says so first.** An entry's optional `notes` hold whether it arrives off (`off`), the
  variables it takes values from (`reads`) and the ones that are not set (`missing`). The dialog shows
  them under the server. An older daemon sends none.

The client detects servers without being asked: the import dialog sends `Import` for every
harness as soon as it opens. Harnesses with the same name and config share one row; a config that
differs, that is off in only one of them, or that holds secrets or reads variables (a preview has
their names, not their values), gets its own row,
and only one row per name can be checked, since rein keeps one server per name. Each row imports
from the first harness listed. Within one harness only its first entry for a name is offered,
because that is the one the daemon imports. After a partial failure the dialog reads again, so it
lists only what is left with the user's choices kept, and the server list is reloaded. An empty
MCP page shows how many servers were found, and the Add server dialog always links to the
import. A project folder is optional and only adds that folder's `.mcp.json` and `opencode.json`, and
the servers Claude Code keeps for it in `~/.claude.json`.

## Secrets

The registry never holds a value. Every environment variable and HTTP header is stored as a
reference such as `mcp/srv_<id>/env/GITHUB_TOKEN` in `mcp.db`; the value lives in the OS keychain
through the `SecretStore` trait. When no keychain is available (headless Linux, WSL), the fallback
is an encrypted file (`mcp-secrets`, ChaCha20-Poly1305 with a `0600` sibling key). Neither the
protocol views nor `Debug` output nor status messages include values. A secret is deleted when it
is removed from a server or the server itself is removed.

A sign-in (its tokens and rein's registration) is kept in the same store under
`mcp/srv_<id>/oauth/grant`, in several entries because Windows limits their size. It is deleted when you
sign out, remove the server, change its URL, turn it into a local command or give it an `Authorization`
header; if the store refuses, the server stays as it is. It never syncs.

A value can also be a 1Password reference such as `op://Private/GitHub/token`. The reference is
what is stored; the daemon reads the value with `op` only when the server starts or connects, and
keeps it in memory ([secrets.md](secrets.md), ADR-151).

Values leave a machine only end-to-end encrypted, and only to the account's own computers you
confirmed (sync, below); rein-connect stores ciphertext it has no key for. ADR-037's "secrets never
leave the machine" now reads that way.

## Sync between your machines

With the account's **Sync skills and MCP servers** switch on (Settings → Account, ADR-135), every
server you add, change, switch or remove on one computer reaches your other computers within
seconds, its secret values included (ADR-136). Each computer runs its own copy: a synced server
is not a share.

- **What syncs.** The definition: name, transport (command, arguments, working directory, URL),
  the *names* of its environment variables and headers, tags, and the on/off matrix (by harness,
  and by machine where you set one). rein-connect stores it sealed with its own key, as it does a
  skill, and reads it to decide a push. Every change is a new revision and its own edit;
  rein-connect stores a push only when it is newer than what it has, so when two computers change
  the same server (even only its token) one change wins and the other is kept as a conflict.
- **Secret values.** A computer that holds a server's values seals them once for each computer
  it trusts, to that computer's daemon key (the X25519 key its Noise transport already uses), with
  its own key as the sender. The packet is bound to the account, the server, the revision, version
  and edit, the sender and the recipient. rein-connect stores one packet per server and recipient
  and can neither open nor forge one. On arrival the values go into this computer's keychain (or
  the encrypted `mcp-secrets` file), never into `mcp.db`, a log or the app.
- **Confirm a new computer, on both computers.** A computer gets no secret value until you
  confirm it on one of your computers that already has them, and accept that computer on it. The
  MCP page there asks **Send MCP secrets to <computer>?** and shows that computer's key
  fingerprint (five groups of four characters); the new computer shows its own fingerprint on its
  MCP page. Send only if the two match. The new computer then asks **Accept MCP secrets from
  <computer>?** with that computer's fingerprint, which it shows on its own page; accept only if
  they match. Either computer may go first: the other one asks once it hears. Only the rein app on
  that computer can answer, not a phone or the web app. **Not this computer** declines, and the
  question does not come back. Computers still waiting for approval (Settings → Devices) are never
  sent anything.
- **Whom a computer trusts: only what you confirmed on it.** A computer sends secret values only
  to computers you confirmed on it, for the key you compared, and takes servers, values and
  removals only from those. There is no exception: not for a brand-new computer, not for the
  first computer that says it confirmed it, not for a computer that synced before. A computer
  saying "I confirmed you" only makes the other ask you. Nothing a computer says about a third one
  counts, and nothing is passed on; never trust because rein-connect lists a computer. A computer
  you declined, or whose key changed since you confirmed it, stays untrusted until you confirm it
  again there (it is asked about again, marked as a changed key).
- **Changes reach a computer through a computer both trust.** When A and C are confirmed on each
  other and B on A only, a change B makes is sealed to A; A applies it and seals it again for C,
  which takes it from A. If A is offline, C keeps running what it has and its page says **Waiting
  for secrets — needs A online**. To remove that dependence, confirm C on B: C then asks **Accept
  MCP secrets from B?**, and once you accept there too, B's changes reach C directly. Each computer
  tells rein-connect exactly whose packets it opens (a computer with nobody confirmed on it opens
  nobody's), so a packet it couldn't open never stands in for one it can; that list only decides
  what rein-connect keeps. When the list changes, the computer says so at once and rein-connect
  wakes your other computers, so the one it now opens sends what it lacks within seconds.
- **What a waiting computer says.** The sync card names what the account lacks: **confirm this
  computer on one of your others** (or **accept this computer on <computer>** when you confirmed
  that one here) when no computer confirmed it yet. Each waiting server names what will bring the
  secrets for the very revision it waits on, from the computer that wrote it (another one with a
  packet for it may not have applied it, so it is not named): **accept <computer>
  on this computer** when one confirmed it and you have not accepted it here; **needs <computer>
  online** when it is confirmed on both sides; **accept this computer on <computer>** when this
  computer is not confirmed there yet. When no computer is known to hold it, the server says only
  that it waits.
- **Waiting for secrets.** A computer runs another computer's definition only once it has opened
  the packet for exactly that revision and edit. Until then the server is listed with the status
  *Waiting for secrets* and does not run, and its switches are off limits; an update that waits
  leaves the version this computer has running. A removal is sealed the same way: a server is
  removed only when one of your computers removed it, never because rein-connect says so. A
  computer never applies a revision older than, or equal to, the one it holds.
- **Held back.** A server one of whose values is missing on this computer, whose values are too
  large to seal (48 KiB per server at most; larger ones are refused when saved), or whose command,
  arguments or URL are too large for one request to rein-connect, does not go out, even before any
  other computer is confirmed; the page says which of these it is, and the rest of the sync goes
  on. It syncs again once you enter its values or shorten it. A computer with more to send than fits one
  request (its first sync, or a server sent to many computers) sends it in several, each answered
  on its own: a server's definition first, its encrypted values in the requests after it; if one
  fails, what went before it stays sent.
- **Conflicts are kept.** If another computer changed a server first, its change is used and
  yours is kept on this computer, with its values, until you choose *Keep this computer's*, *Use
  the synced one* or *Keep both* on the MCP page. Two computers that each had a server with the
  same name before syncing are joined only when the definition and the values are the same;
  otherwise both are kept, each computer runs its own, and the page asks. Whatever you choose, the
  replacement is written before the original goes, and share grants move with it. Values that
  arrive by sync are written under keychain entries of their own and swapped in with the server,
  so a keychain that fails halfway never leaves a server with old and new values mixed. The
  server runs with the new values as soon as they are swapped in; old values the keychain will
  not delete right away are deleted at the next sync or start. The server starts with the values
  just written, not read back from the keychain, so a keychain that fails a read at that moment
  doesn't leave it stopped.
- **A computer's key changes** (a reinstall that kept the device): packets sealed to or by its old
  key stop counting and are no longer served (each packet carries the key it was sealed with), so
  it lacks those values again, and the computers that confirmed the old key ask you about the new
  fingerprint, marked as a changed key; once confirmed, they exchange secrets with it again.
- **Removing a computer.** Revoking a computer in Settings → Devices deletes every packet sealed
  to or by it, and every "I confirmed you" it sent or was sent, in the same transaction. It cannot
  take back values that computer already opened: if a device is lost, rotate the tokens themselves
  at their providers, then update them here.
- **Sync off, another account.** With the switch off nothing is sent or applied, and each
  computer keeps its servers. Signing in again to the same account keeps what this computer has.
  Signing in to another account first removes the servers (and their secret values) that came
  from the previous account; that account then gets only this computer's own servers.
- **An older rein-connect.** One without MCP sync answers 404; the MCP page says it needs the
  update, and servers keep working on each computer.
- **Sharing stays for one-machine servers.** A stdio server whose command exists on one computer
  only can be switched off for the others (the machine switch, which syncs) and shared from the
  computer that runs it.

## Cross-machine sharing

A server can be shared with another machine with `Share { name, to_machine, policy }`. The policy
is enforced by the **owner**:

- `allowed_tools: None` allows every tool; `Some(list)` is authoritative;
- `confirm_tools` (and `confirm_all`) require an approval on the owning machine before each call.
  The owner's daemon raises a pending card showing the caller, `server__tool` and a bounded
  arguments preview. It is answered with `RespondApproval { approval_id, decision }` by a client
  holding the `approve` scope; `PendingApprovals` re-reads the set after a reconnect. An approval
  expires after two minutes, is cancelled when the tunnel drops, and fails closed on either. A
  grant change — unshare, policy narrowing, server removal or peer revocation — withdraws the
  matching cards. After the answer, and again immediately before dispatch, the owner re-reads the
  grant and re-checks the authenticated peer, so a call whose grant changed while its card was up
  is refused (`GrantChanged`) instead of running;
- `allowed_devices` holds **connect device ids of peer daemons**, not ids of phones or other user
  devices. `None` admits the target machine's own daemon only. `Some(list)` compares the device id
  the owner recorded on that peer daemon's `host` registry entry when the peer was discovered
  (the `device_id` column of the daemon device in Settings → Devices), never a value claimed in
  the handshake frame;
- every protected operation on a persistent tunnel — `tools/list`, `tools/call`,
  `resources/list`/`read` and `prompts/list`/`get` — passes one guard before
  dispatch. It re-checks the authenticated peer, the current share and `allowed_devices` on the
  request itself, so unsharing, narrowing the policy or restricting devices applies to a tunnel
  that is already open, not only to the next `tools/call`;
- every remote call is audit-logged locally with the authenticated device key, the machine, the
  server, the tool and the outcome.

The caller is authenticated by its Noise key alone. The owner's device registry must list that key
as a peer daemon (`host` role) for the target machine; a user device key (even one with every
scope) is refused, and the `machine` / `device_id` in the handshake frame are checked against the
registry and refused on any disagreement.

The target machine (B) is a sibling daemon of the same account. It reaches the owner (A) over the
same Noise transport as `/secure`, on A's `/secure-mcp` route, authenticating as **its own daemon
key**. After the internal handshake the tunnel carries JSON-RPC frames. The owner re-authorizes
every protected request (tools, resources and prompts), strips namespaces on `tools/list` and
re-adds them on `tools/call`, and never forwards
credentials: the upstream server runs on the owner. A proxied server cannot be re-shared.

The owner does not stop reading the tunnel while a call waits for approval: a pending card never
blocks the next `tools/call` on the same tunnel, and at most eight calls run at once. When every
path to the caller is gone, that tunnel's pending cards are withdrawn through
`mcp_share_approval_resolved` with decision `cancel`, and the calls still in flight are dropped.

### How a share reaches the target

1. **Peers.** Each daemon keeps a `PeerDirectory`: for every other daemon it may talk to, the host
   id a share names, the pinned Noise key, its connect machine id and its relay address, plus any
   `ip:port` endpoints (LAN, tailnet). A signed-in daemon fills it from rein-connect (the account's
   daemon devices and machines), re-reading it when the relay reports a snapshot, presence change,
   pairing or revocation. Embedders can add peers with `PeerDirectory::replace_source`. Peer keys
   are admitted to, and revoked from, the secure transport allowlist by the directory. Admission
   is decided from the registry: a peer is skipped only when a `host` entry for its key exists and
   the transport already allows it. A failed `register_host` write is retried on the next peer
   report with bounded backoff, and a `client` key is never re-roled to make it fit.
2. **Grant discovery (pushed).** B opens a `grants` session on A's `/secure-mcp`
   (`{"rein_mcp_grants": "rein-mcp-grants-1"}`). A derives B's machine from the verified key,
   sends the full set of grants for it, and sends a new snapshot whenever a share is added, changed
   or removed, a server is removed, or B stops being a peer. Nothing polls. If the session drops, B
   unregisters everything from that peer and reconnects with backoff (500 ms to 30 s); the fresh
   snapshot is the reconciliation.
3. **Registration.** For each granted server B builds a `TransportMcpTunnel` from every candidate
   path and calls `McpHub::register_remote`. The multipath engine probes direct LAN and tailnet
   sockets first and ranks the relay last, so a relay-only pair still connects. B's harnesses then
   see `server__tool` like any other server, and B's `ListServers` shows it with `runs_on` set to
   the owner. If the name is already taken on B (a local server or another peer's), it is
   registered as `<name>-<owner host>` (numbered after that). A share never takes a name from a
   server configured on B: if one is added under a shared server's name, the share moves to a free
   alias the next time its grant changes, and withdrawing it never stops the local server.
4. **Teardown.** `Unshare`, removing the server on A, revoking B's device or machine (the peer
   disappears from A's directory, which also revokes its key and closes live sessions), a dropped
   connection, or the owner leaving B's directory all call `McpHub::unregister_remote`.

### Relay path

When two machines share no LAN or tailnet route, the tunnel uses the same rein-connect relay as
the client protocol. A daemon cannot open a second relay WebSocket (connect keys a peer by device
id, so the second socket would evict the control connection), so peer sessions are multiplexed as
new `conn_id`s over the daemon's existing authenticated socket. Each `RelayOpen` carries an
explicit `service`: `secure` is the original client route, and `secure_mcp` reaches only the
peer-only `/secure-mcp` listener.

Connect admits a daemon-initiated session only when the target machine belongs to the same
account and is not the caller's own machine, and only when its daemon is online. The owner still
authorizes the actual caller by the Noise key registered as a `host`; the relay check narrows who
may ask, it does not grant access. User devices are refused `secure_mcp` outright.

Phones are clients and never run servers or hold shares. Revocation of a sibling daemon is
noticed on the next relay event, not instantly.

## MCP Apps

A server that follows the [MCP Apps](https://github.com/modelcontextprotocol/ext-apps) extension
(revision 2026-01-26) can give a tool a view: `_meta.ui.resourceUri` names a `ui://` resource whose
contents are HTML (`text/html;profile=mcp-app`). rein shows that view inline under the tool call,
on the desktop, the phone and the web app, and through the relay
([ADR-149](decisions.md#adr-149-mcp-apps-render-inline-through-the-hub-math-in-replies-loads-lazily)).

- **The hub forwards it.** `_meta` on tools, results and resource contents now passes through the
  hub untouched, and the hub tells every server it connects to that it renders apps (the
  `io.modelcontextprotocol/ui` extension with the `text/html;profile=mcp-app` MIME type in its
  client capabilities). When a harness calls a tool with a view under a thread's token, the hub remembers
  the call for that thread; when the harness reports the finished call, the daemon attaches the app
  (server and its identity, tool, resource, bounded arguments and result) to it as
  `ToolCall.mcp_app`, and the journal keeps it. A device's offline cache never keeps it. Tools marked app-only (`_meta.ui.visibility: ["app"]`) are not listed to the model and
  a harness cannot call them.
- **The daemon resolves the app.** Every app request names only the thread and the tool call. The
  daemon finds that call in its own journal and takes the server and `ui://` resource from it, never
  from the client. The server must still be the same upstream. Each server has an upstream
  *revision*: an opaque id saved with it. The revision changes when its command, arguments,
  directory, URL, variable or header names, or one of their values changes, and when it is
  removed and added again. It stays across a rename, a change of tags or switches, and sync moving
  its values to other storage keys. An app is bound to the revision that ran its call. Every
  request the app makes (its document, its resource, a tool lookup, a tool call) carries that
  revision, and the computer that runs the server refuses it if it now runs another one. For a
  shared server that computer is the owner: the revision travels with each request over the
  tunnel. The other computer's copy of the grants is not trusted for this. Secret values are
  compared only when the server is saved, and are never hashed or sent. A replaced server and a
  server whose apps are off under the name it has now are both refused as a `conflict`, which the
  app shows as a quiet line with nothing to retry. A call that showed no app, or a thread the
  computer does not have, is refused.
- **The daemon reads the view.** `ReadAppDocument` fetches that resource from the server, only when
  one of that server's tools declares it and the server answers with that exact URI in the
  `text/html;profile=mcp-app` type (plain HTML or another resource is refused), at most 5 MiB, in
  parts that each fit one transport frame. A shared server's owner sends it over the tunnel in parts
  too (`rein/readAppDocument`), so an app larger than one 512 KiB frame works across computers.
- **It runs sandboxed.** The frame has `sandbox="allow-scripts allow-forms"` (no same origin, no
  popups, no top navigation). Its policy allows only the origins the app declared in
  `_meta.ui.csp`; an app that declared none gets no network. The `allow` attribute lists only the
  device features it asked for in `_meta.ui.permissions`. On the desktop and the phone the document
  is served from the `rein-preview` origin with a header policy wide enough for anything the app may
  declare (`https:`/`http:`/`wss:`/`ws:` connections, frames, `blob:` images), so the app's own
  declared policy is the one that decides. The hosted web app frames apps in a loader of their own,
  `/app/mcp-app-frame.html`, which rein-connect serves in the same CSP sandbox under a header
  policy just as wide for `https:`/`wss:` (an `https:` page cannot open `http:` or `ws:`). HTML
  previews keep their own narrow loader.
- **The bridge is bound to one document.** The document's first script hands rein a private
  `MessageChannel` port with a secret only that document knows. rein answers only over that port and
  acts on a message from the frame only once the port confirms the same document is still there.
  If the app navigates, writes another document over itself or the frame loads again, the bridge
  stops for good and its pending requests are dropped.
- **The bridge.** The app talks JSON-RPC over `postMessage`. rein answers `ui/initialize` (theme,
  colours, width, locale, and `toolInfo` with the rendering tool's full definition when the server
  still lists it), sends the call's arguments and result, follows `size-changed` and sends
  theme and width changes. An app may call `tools/call` and `resources/read` on its own server
  only, under the thread's scope, and only tools whose visibility includes `app` (a tool with no
  visibility list is visible to both, as the spec and T3 Code read it). `resources/read` reaches
  only the app's own `ui://` resource, the exact URI it was shown from. Once an app is turned off or
  closed, an answer still on its way (a document part, a tool lookup) is dropped: it never mounts
  the app again or raises a question. A tool that is not annotated read-only, a link
  (`ui/open-link`) and a message to the thread (`ui/message`) each wait for your yes in a bar under
  the app. The bar names the real tool, shows the full arguments or message (scrolling, with
  **Show all** on a small screen), and its buttons take no click for half a second. Messages over 1 MiB, unknown methods and malformed
  messages get a JSON-RPC error. Full screen, `ui/update-model-context` and downloads are not
  offered.

### Pages from rein's own tools

`rein__html_render` shows a page the agent wrote in the same frame
([html-preview.md](html-preview.md#pages-an-agent-shows-in-the-thread), ADR-277). There is a new page
per call, so the tool names it in its *result* (`_meta.ui.resourceUri`), not in its definition. The
hub accepts that from built-in tools only, takes it out before the harness sees the result, and
records the call like an app's, with `server_id` `rein`. The document comes from the provider that
keeps it, always without origins or device features. Every other app request for it is refused, since
it has no server.

### Turning apps off

Each expanded server row has an **Apps** switch (**Show its apps in threads**). It is
on by default and applies to this computer's threads only (it is stored in `mcp.db`, beside the
synced definition, not in it). With it off the tools still run; their views are not recorded or
served (`SetAppsEnabled`). The change reaches open apps of that server on that computer at once
(`McpAppsChanged`, which carries the server's identity, so an app shown before a rename closes
when the server is switched off under its new name); they close, and a thread opened later shows a
quiet "Apps are off" line in their place. The switch belongs to the server, not its name: a
shared server keeps its switch when it is bound again under another name here, a server you add
under a shared server's old name starts with its own, and a rename keeps it. Removing a server
drops its switch. A server waiting for its synced secrets cannot be switched, like its other
switches. An older daemon sends no switch, and the page hides it.

## Protocol operations

`ClientRequest::Mcp { request }` carries every operation:

`ListServers`, `Upsert`, `Create`, `Update`, `Remove`, `SetEnabled`, `Import`, `ApplyImport`,
`ResolveConflict`,
`Share`, `Unshare`, `PendingApprovals`, `RespondApproval`, `ListTools`, `TestCall`,
`ListOutsideAgents`, `RevokeOutsideAgent`, `AgentTools`, `SetAgentToolsEnabled`, `SetAgentCapability`,
`SetCouncilSettings`, `SignIn`,
`FinishSignIn`, `SignOut`, and for MCP Apps
`SetAppsEnabled`, `ReadAppDocument`, `GetAppTool`, `CallAppTool` and `ReadAppResource` (the last
four name a thread and a tool call; its harness's scope applies. `ReadAppDocument` and `GetAppTool`
need `view`; `CallAppTool` and `ReadAppResource` need `approve`).

`Create` adds a server only when its name is free (`conflict` otherwise). `Update { id, expected,
patch }` changes the server with that id: `patch` carries only the changed name and/or transport
(tags and switches are never part of it), and the hub refuses with `not_found` when the id is gone
and with `conflict` when the server's name, transport view or `revision` no longer match
`expected`, or a new name is taken. A rename keeps the id, so the registry swaps the name in one
write. Both are sent only to a daemon whose `hello` sets `mcp_edits`; the editor uses `Upsert`, with
the client-side checks above, on older ones. `McpServerView.revision` is the opaque upstream
revision (ADR-149) the editor sends back.

`SignIn { name }` answers `McpSignIn` with the page to open, its host, the redirect address and when it
stops waiting; `FinishSignIn { name, address }` takes the address a browser elsewhere ended on. They are
for servers whose view has `sign_in` (`needed` or `signed_in`), which `McpServerStatus` events carry too.
An older daemon never sends it, so a client offers nothing there.

The legacy `McpList`, `McpUpsert` and `McpRemove` requests are mapped onto `ListServers`, `Upsert`
and `Remove` for older clients. Responses use `McpServers`, `McpServer`, `McpImportPreview`,
`McpTools`, `McpCall`, `OutsideAgents`, `AgentTools`, or `Ack`; errors use the standard protocol
error shape.

## Extension point

rein's own tool sets register a `ToolProvider` with `McpHub::register_provider`. A provider owns a
namespace, lists tools for a scope, and executes calls. The built-in `EchoProvider` exposes
`rein__echo` (and `rein__server_info`); subagent, preview/render and forge tools plug in the same
way without changing the hub, the HTTP layer or any adapter.

A built-in tool's text is capped at 80 KiB, under what Claude Code accepts from one MCP call: a
longer one loses its structured copy first, then its text is cut with one note that tells the
agent to ask for less at a time (ADR-224). Images, audio and blobs (a device or browser screenshot)
are never counted or cut; they have their own limits where they are made.

The thread-scoped PR tools and `thread_status` are the `AgentToolsProvider` in
`crates/rein-daemon/src/mcp_server/agent_tools.rs`. The five memory tools (`rein__memory_search`,
`_get`, `_remember`, `_update`, `_forget`) are the `MemoryToolsProvider` in
`crates/rein-daemon/src/memory/tools.rs`, listed only while Settings → Labs → Memory is on, the
harness's rein-tools switch is on and memory is not off for the thread or its project
([memory.md](memory.md), ADR-088, ADR-240). `memory_list`, `memory_context` and
`memory_feedback` are no longer offered to harnesses. The browser tools (`rein__browser_open`,
`_navigate`, `_snapshot`, `_screenshot`, `_click`, `_type`, `_press`, `_scroll`, `_wait_for`, `_close` and the others in
[browser.md](browser.md#agents-in-the-browser-labs)) are the `BrowserToolsProvider` in `crates/rein-daemon/src/browser_agent.rs`, listed only while Settings →
Labs → Agent browser access is on and the harness's rein-tools switch is on; each call goes to a
desktop app that hosts the browser (ADR-148, ADR-275), or to the computer's own when that is on
(`crates/rein-daemon/src/server_browser`, ADR-283). `rein__browser_record_stop` answers with a video attached to the thread. `rein__browser_evaluate` is listed only with
the second switch, **Agents can run JavaScript**. `rein__html_preview` and `rein__html_render` are the
`HtmlToolsProvider` in `crates/rein-daemon/src/html_tools/`, listed while the harness's rein-tools
switch is on (ADR-277). Outside agents use the same `/mcp` route with
an OAuth token and a smaller tool set; see [outside-agents.md](outside-agents.md).

### Optional tools for full-access turns

Under Settings → Access, enable rein tools for the harness and then choose the additional
permissions it needs. These switches start off. Only a local top-level thread you started can
use these tools during a full-access turn. Each call checks the active turn and current settings.
An agent cannot delegate this permission by launching another thread or creating a fork.

**Act on pull requests and CI** allows changes without a second confirmation. A pull request
must belong to a remote of the thread's workspace or already be linked to the thread.
The names below omit the `rein__` prefix.

| Tools | What they do |
| --- | --- |
| `pull_request_read`, `pull_request_create`, `pull_request_update` | Read a revision, push and open a PR, or edit its title and body. |
| `pull_request_respond`, `pull_request_review`, `pull_request_merge` | Discuss and resolve threads, submit a review, or merge. Approval and merge require the expected head SHA. |
| `ci_logs`, `ci_rerun` | Inspect a bounded log excerpt or rerun check suites with failures. |
| `link_pull_requests`, `unlink_pull_requests` | Link or unlink up to 20 PRs, reporting results individually. |

`pull_request_create` succeeds once the PR exists. `draft_error` says that it was
created but is not the draft asked for, and `link_error` that it is not linked to the
thread; neither is a reason to create it again.

GitHub supports the full set. Other forges may decline a write or log request that their
client does not support.

**Work with issues** allows reading, filing, commenting on, closing and linking tracker
issues without a second confirmation. The tools reach the workspace's repositories, the
project's Linear team and Jira project, and issues already linked to the thread. They
refuse pull request numbers ([forges.md](forges.md#issue-tools-for-agents)).

| Tools | What they do |
| --- | --- |
| `list_issues`, `issue_read` | List or search a tracker, or read an issue with its assignees, linked PRs and comments. |
| `issue_create`, `issue_comment`, `issue_set_state` | File an issue and link it to the thread, comment, or close and reopen. A comment on a Jira Service Management issue must say `internal` or `public`. |
| `link_issue`, `unlink_issue`, `list_thread_issues` | Manage the issues linked to the thread. |
| `list_issue_filters` | List your saved issue filters, which `list_issues` accepts by name. |

**Work with other threads** allows an agent to reach other top-level threads across projects.
Two linked computers with this switch on can list each other's redacted thread summaries
and project names and paths. History and control stay on the local computer.

| Tools | What they do |
| --- | --- |
| `threads_list`, `threads_search`, `threads_read` | Find conversations and inspect their history. Use `machine` with `threads_list` to list a linked computer. |
| `threads_launch`, `threads_launch_many` | Start a thread or share a checkout among several new threads. |
| `threads_send`, `threads_wait`, `threads_interrupt` | Send work, follow a run or interrupt it. |
| `thread_rename`, `thread_organize`, `thread_groups`, `thread_group_update` | Name and organize conversations. |
| `thread_queue`, `thread_queue_update`, `thread_questions`, `thread_question_answer` | Manage waiting messages or answer a supported question. Permission prompts still require human approval. |
| `thread_settings`, `thread_configure` | Read or change thread options within the existing access limit. |
| `thread_fork_points`, `thread_fork`, `thread_transfer_status`, `thread_merge_back` | Fork at a completed turn or send the fork's new text back as a prompt in its source thread. |
| `attachment_upload_begin`, `attachment_upload_chunk`, `attachment_send`, `attachment_discard` | Upload and send files as chunks. No local path is accepted. Pending uploads expire after one hour or a daemon restart. |

**Manage this computer and MCP servers** also lets an agent choose where to run work:

| Tools | What they do |
| --- | --- |
| `machines_list` | List your computers. With `include_load`, each online one also reports its free memory, CPU and running threads, or `load_unavailable` with the reason. |
| `environment_read` | Read this computer's system, load and preferences. With `machine`, read another computer's system and load; its preferences are read only there. |

Another computer answers only while this switch is on there too
([subagents.md](subagents.md)). A reading more than a minute old gives no level (`stale`),
so it is never mistaken for a free computer. No tool lists processes or returns a credential.

Agent messages, file sends and fork merges identify the sending agent. A Stop
continues to block these messages until the person sends a message or explicitly
asks the agent to continue. In the latter case the agent can pass `after_stop: true`.
An upload refused because of a Stop stays available until it expires.

### Project, environment and conversation tools

- **Manage projects** enables `projects_list`, `projects_read`, `projects_create`,
  `projects_update`, `projects_remove` and the `projects_clone` operations.
  Removing a registration leaves its directory in place.
- **Manage this computer and MCP servers** enables `machines_list`,
  `machine_pair_request`, `machine_unlink`, `environment_read`, `environment_update`,
  `mcp_servers_list` and `mcp_server_update`. The person approves pairing,
  unlinking and server changes in the app. Only the person handles pairing codes.
- **Move and import threads** enables checkout inspection, worktree moves,
  handoff and conversation import. A move of another thread also needs thread
  coordination. Use `conversation_import_scan` to select a saved session, then
  `conversation_import` to import just that session. Repeating an import with
  a prompt sends that prompt again.
- **Work with issues** enables reading and filing issues, changing their state,
  posting comments and linking or unlinking them in the current project.

### Appearance tools

`appearance_read` and `appearance_update` read and change the theme and the sidebar of a connected
rein app, for a full-access turn of a top-level thread. They take fixed choices, switches and
`#rrggbb` colours, never CSS ([appearance.md](appearance.md#agents-changing-how-rein-looks)).

### Phone widget tools

**Manage home screen widgets** (Settings → Sharing & access, off by default) lets a full-access turn of a
top-level thread keep small widgets for your phone's home screen (ADR-276,
[mobile-notifications.md](mobile-notifications.md#widgets-your-agents-keep)).

| Tool | What it does |
| --- | --- |
| `phone_widgets_list` | Lists this computer's widgets: content, last change and whether this thread keeps each. |
| `phone_widget_create {title, value?, detail?, progress?, rows?}` | Makes a widget after you approve it on a card that shows its whole content. |
| `phone_widget_update {widget_id, …}` | Changes the fields it names; `null` clears one. |
| `phone_widget_remove {widget_id}` | Removes it. |

The thread that keeps a widget changes and removes it without asking again. Any other thread waits
for your approval, and an approved change hands the widget over to it. A computer keeps at most 12.
A widget is single lines of text: 40 characters for the title and the value, 120 for the detail, a
percentage, and five rows of 32 characters a side. There is no field for a URL, script, image or
action. Text that looks like a credential or hides characters is refused.

### Council review

**Council review** starts off on every computer. While it is off, agents see neither
`rein__council_review` nor any instructions to run it.

**When enabled**, run the council after each major piece of work, such as a complete feature
or migration. Skip individual edits. **Always review the final changes before merging a PR.**
If a review fails, address the findings and run a fresh round on the revised work. This is
guidance for the agent. The tool does not merge the PR or enforce a branch protection rule.

1. On the computer that will run the review, sign in to the coding agents you want to use.
   For API models, add and test each model under **Settings → Providers → Text generators**.
   Rein supports [Anthropic and OpenAI-compatible APIs](text-generation.md), including gateways
   and local servers. Keep API keys in the generator settings.
2. In **Settings → Sharing & access**, allow rein tools for the calling harness. Under
   **Council review** on that computer, switch on **Let agents ask the council**. Use
   **Add reviewer** to choose each generator or coding agent and its model. Set the passing
   score from 1 to 10 (default 9) and click **Save**. Only then can a
   [local full-access turn](#optional-tools-for-full-access-turns) use the tool.
3. Ask the agent to call `rein__council_review` with the goal, the actual work (for example,
   a diff) and relevant evidence in `work`. A PR number alone gives a text generator too
   little to review. The tool rejects work over 96 KiB. Omit secrets and only submit material
   you can share with every provider.

For example, choose a Codex model, a Claude Code model and a saved local generator.
The corresponding `AgentTools` response includes a setting like this, with the model
names and generator ID from your computer.

```json
{
  "council": {
    "enabled": true,
    "threshold": 9,
    "reviewers": [
      { "kind": "harness", "harness": "codex", "model": "gpt-5-codex" },
      { "kind": "harness", "harness": "claude_code", "model": "opus" },
      { "kind": "generator", "generator_id": "tg_019b6670d60070008a41aa407ce785d7" }
    ]
  }
}
```

An example tool argument for a small change is

```json
{
  "work": "Goal: accept exactly 10 MiB. Diff: - if size >= LIMIT { reject() }\n+ if size > LIMIT { reject() }\nTests cover LIMIT and LIMIT + 1."
}
```

Each call starts one parallel round with the saved panel of 1–8 reviewers. Text generators
get the submitted text and review instructions. Coding agents run as supervised
[child threads](subagents.md) in the shared checkout with instructions to avoid edits and
tool calls. They use the harness's default effort, with fast mode off. Each reviewer can
incur provider charges. Allow room for all coding-agent reviewers under the active subagent
limit in **Settings → Threads**. If reviews time out, send a smaller, self-contained diff
or choose a faster model.

Following [Theo's council skill](https://github.com/t3dotgg/tstack/blob/main/skills/council/SKILL.md),
**every reviewer must meet or exceed the threshold**. Scores are never averaged. At 9/10,
scores of 9, 10 and 8 fail. Read each reviewer's feedback in the result to see what to fix.
A missing score, unusable feedback, provider error or 45-second timeout also fails the round, even
if every other reviewer gives a 10. The result identifies the affected reviewer. Check
the generator's API key and model, sign back in to the harness, or replace an unavailable
reviewer in **Council review** before trying again.

The structured result includes `verdict`, `passed`, `threshold` and `reviews` in the order you chose.
Each reviewer has a `name`, `status` and either a whole-number `score` from 0 to 10 with
`feedback`, or an `error` explaining why it couldn't give a score.

### Workflow tools (Labs)

**Manage workflows** (Settings → Sharing & access, off by default) lets a full-access turn of a
top-level thread work with this computer's durable workflows ([workflows.md](workflows.md)). The
tools also need Settings → Labs → Workflows; while either is off they are not listed and a call is
refused, reads included. A thread that a workflow step started cannot use them.

| Tool | What it does |
| --- | --- |
| `workflows_list {workflow?}` | Lists the workflows with their start form, schedule and file errors. With `workflow`, one of them with its steps. |
| `workflow_start {workflow, payload?, tags?, subject?, idempotency_key?}` | Starts a run. Repeating a key with the same payload returns the run it already started. |
| `workflow_runs {workflow?, tags?, subject?, active?, limit?}` | Lists every active run and the latest finished ones (20, at most 50), newest first. An answer holds at most 100 runs. |
| `workflow_run_read {run_id, step_id?, offset?}` | Reads a run and its steps, with the last 2,000 characters of each output. With `step_id`, the step's saved output in pages of 12,000 characters. |
| `workflow_signal {run_id, signal, payload?, signal_id?}` | Sends a signal. Its fields are checked against the run's own definition. |
| `workflow_resume {run_id}` | Runs a failed run's failed step again, like **Retry step**. |
| `workflow_withdraw {run_id, step_id, reason?}` | Takes back a question the run is asking you. |
| `workflow_cancel {run_id}` | Cancels a run and the runs it started. |
| `workflow_values_list`, `workflow_value_read`, `workflow_value_set`, `workflow_value_delete` | Work with the text values kept for one workflow: at most 1,000 of 64 KiB each. |

- **Agents cannot answer a run's question.** A withdrawn question ends as its time limit would end
  it, with no choice recorded: the run fails there, or goes on when the step says
  `on_timeout = "continue"`. Give a question that must be answered no `on_timeout`.
- Every value call names its workflow and reaches only that workflow's values.
- A value that looks like a credential is refused. Everything returned is masked for credentials
  before it is cut to size, and `workflow_value_read` says when something was hidden.
- What an agent puts in a start, a signal or a reason is treated like a webhook's text: later agent
  steps get it wrapped as untrusted data.
- No tool sends or edits a definition, shows a webhook path or changes the Labs switch.

### Recall tools (Labs)

While Settings → Labs → Compaction checkpoints is on, agents can get back what a compaction took out
of their context ([compaction.md](compaction.md), ADR-245, ADR-246). All act on the calling thread
(and, for search, the threads it was forked from), on this computer only.

| Tool | What it does |
| --- | --- |
| `checkpoint_get {id?}` | rein's checkpoint of a compaction: the latest when `id` is omitted. Of a fork's source, only what the fork inherited. Every string is masked for credentials. |
| `thread_search {query, kind?, limit?}` | Searches the thread's own history: messages and finished tool calls (name, summary, path, the last 4 KB of output), masked for credentials (the redactor, `detect` and the live-secret check) before it is indexed and again in every snippet. `kind` is `message`, `tool`, `error` or `file`; `limit` 1–20 (default 10). Returns `{hits: [{entry, role, kind, snippet, why}]}`, ranked by BM25 with hits matching every word first. |
| `thread_read {entries: [N…]}` | Exactly those entries (at most 20), numbered as `thread_read` pages and checkpoint items `[#N]` number them; a tool call comes back with its output tail. Not combined with `start`, `count` or `offset`; numbers the history does not have are listed under `missing`. The `entries` argument is only in the schema while the switch is on. |

### Stopping a Claude workflow

`claude_workflow_stop {task_id, thread_id?}` stops one workflow Claude Code runs by itself (its
`Workflow` tool) and the agents it coordinates. The conversation goes on: rein sends Claude's
`stop_task` control request, never an interrupt. `task_id` is the coordinator's task id, or the id of
the tool call that launched it; `thread_id` defaults to the calling thread. Only a workflow the
thread's live session reported can be named. An unknown id sends nothing and the error lists the
running ones, because Claude answers `success` even for an id it never had (checked against 2.1.358).
It is offered only while the machine's thread coordination capability is on, to a full-access turn
of a top-level thread.

| `status` | Meaning |
| --- | --- |
| `stopped` | Claude reported the workflow stopped. |
| `stop_requested` | Claude took the request but did not report the end within five seconds. |
| `completed`, `failed` | It ended by itself. `already_ended` says it had before the call. |

### Placing threads

`thread_organize {action, thread_id?, until?, minutes?}` places one thread; `thread_id` defaults to
the calling thread. It is offered under the same rule as the other thread tools, and every other
thread it names is checked the same way.

| `action` | What it does |
| --- | --- |
| `pin`, `unpin` | Adds or removes the pin. |
| `snooze`, `wake` | Hides the thread `until` a time or for `minutes`, or ends that. |
| `settle`, `reopen` | Puts a finished thread away in Settled, or brings it back. |
| `archive`, `unarchive` | Takes the thread out of the sidebar with its history kept, or restores it (ADR-274). |
| `mark_unread` | Shows the last finished turn as not seen until the person opens the thread. Refused when no turn has finished. |

A thread that is running or waiting for the person cannot be settled or archived, so an agent
cannot archive its own thread during a turn. `threads_list` leaves archived threads out unless
`include_archived` is true. `threads_search` finds them, and each carries `archived_at`.

For another page of local `threads_list` results, pass the returned `next.after` as `after`
with the same filters. It records the last activity time and thread ID, so newer arrivals
and removed rows do not shift the next page. Older calls can still use `offset`. A linked
computer's list still uses the offset in its reply. Search results and their continuation
cursors count only threads the caller can access.

### Waiting tools

An agent can end its turn without its thread reading as finished
([ADR-078](decisions.md#adr-078-a-turn-that-ends-into-a-wait-leaves-the-thread-waiting-not-done)).
Each of these leaves a wait in `ThreadSummary.waits`; while one is pending, the thread shows
Waiting instead of Done and no "finished" notification is sent. All of them act on the calling
thread only.

| Tool | What it does |
| --- | --- |
| `watch_pull_request` / `unwatch_pull_request` | A watched PR is polled every two minutes; a change to its checks, reviews, comments or state starts a turn, once no other turn runs in the thread. The answer says how the checks stand now, and with `watching: false` that the PR has already ended. The watch ends on merge or close ([forges.md](forges.md#thread-links-and-watching)). |
| `background_wait` | Marks background tasks the agent waits for: Claude Code's background commands and Monitors by the task id it reports (background agents count without a mark), or a name of the agent's own with a `label` for work rein cannot see (on Claude Code an unknown id without a label is refused, so a mistyped task id cannot hold the thread). A mark ends when the harness reports the task gone, after `timeout_minutes` (default 60, at most 1440), or with `waiting: false`. |
| `schedule_wakeup` | Sends `prompt` into this thread after `delay_minutes` or at `at`, rounded up to the minute and at most a week ahead. It is a once task in Settings → Scheduled tasks. |
| `schedule_task` | A scheduled task on any clock schedule (not a webhook) that sends into this thread with its harness, model and permissions. A recurring task does not hold the thread. |
| `list_scheduled_tasks`, `delete_scheduled_task`, `run_scheduled_task_now` | The tasks that send into this thread; another thread's tasks are not visible. |
| `thread_status` | Also lists the thread's waits. |

Claude Code's own waits count too: a background agent or workflow, a background command or
Monitor the agent marked, and a `ScheduleWakeup`. When one finishes or comes due, Claude starts a
turn by itself; rein opens a turn for it so the output appears in the thread. A turn an outside
agent started cannot schedule tasks or wake-ups.

Stop on a waiting thread (no turn running) ends the agent's marks, the hold of Claude's own work
and wake-up, and the thread's pull request watches. A scheduled wake-up stays until it is deleted
and subagents until they are stopped, so a thread waiting only on those offers no Stop.

### The session lives as long as its work (ADR-228)

Claude Code runs background agents, background commands, Monitors and its scheduled jobs inside
its own process, so ending the process ends them. rein keeps that in mind:

- **Changing effort keeps the process.** An effort change is applied to the running Claude process
  (the CLI's `apply_flag_settings` request), as a model or mode change already was, and counts
  as applied once the process reports it running that effort. Only clearing the effort, or a
  Claude Code that does not take it in place, needs a new session.
- **A change that needs a new session waits for the work.** While the thread is Waiting on a
  background agent, a marked task or a wake-up, rein keeps the session and refuses your next
  message with: wait for the work to finish, or press Stop, then send again. Stop releases the
  wait (as above), and the next message then starts the new session. A message rein sends by
  itself (a scheduled run, a wake-up) runs on the session as it is, and the change applies once
  the work is done. A plain background command, as often a dev server, does not hold the change
  back. Two cases still replace the session at once, because keeping it would be unsafe: rein's
  tool token for it was revoked, or a turn capped to a stricter permission mode would otherwise
  run on a more permissive session.
- **Scheduled jobs keep an idle session.** A `CronCreate` job or `/loop` lives only in the Claude
  process. rein reads them from the calls (a `CronCreate` result adds one, a `CronDelete` result
  removes it, a one-time job is spent once it fires) and does not end an idle or settled thread's
  session while one remains, for up to 24 hours after the newest job. A loop that fires more often
  than the idle timeout keeps the session alive through its own turns anyway, so for those
  Claude's own expiry of recurring jobs is the real limit. A `durable` job is saved to
  `.claude/scheduled_tasks.json`, outlives the process and is not counted. They are not waits:
  the thread does not read as Waiting, and Stop leaves them alone. They do not block a fresh
  session when the context is full. When a session that kept jobs ends anyway (the 24 hours
  passed, a full context, a settings change, an update), the thread says how many stopped.

## Tests

- `crates/rein-mcp/tests/mcp_stdio.rs` starts a real stdio MCP fixture process behind the HTTP hub
  and covers auth, negotiation, namespacing, tool calls, resources, prompts and token scopes.
- `crates/rein-mcp/tests/mcp_upstream_lifecycle.rs` crashes and exits the fixture to check the
  server is started again, and stops a hanging call to check the server hears of the cancel;
  `crates/rein-mcp/tests/mcp_stdio_tree.rs` (Linux) checks a stop ends a process the server
  started and the ledger record.
- `crates/rein-mcp/src/oauth_tests.rs` signs in against a fake authorization server: discovery,
  registration, PKCE, the issuer checks, one refresh for many calls, rotation, a cancelled call, a store
  that fails, and tokens that never leave the server's origin.
- `crates/rein-mcp/tests/mcp_apps.rs` runs the fixture with `--apps` and covers `_meta`
  forwarding, app-only tools, remembering a call per thread, the document in parts, which tools an
  app may call, and the per-server switch.
- `crates/rein-daemon/tests/integration/mcp.rs` covers the protocol operations, secret non-leakage in the
  SQLite registry and views, and two daemons proxying a shared server over the encrypted tunnel.
- `crates/rein-daemon/tests/integration/mcp_peering.rs` boots two daemons with no hand-built tunnel, shares a
  real stdio server, and asserts it appears on B, is callable, follows a policy change and
  disappears on unshare and on peer removal.
- `crates/rein-daemon/tests/integration/e2e_mcp.rs` (ignored by default) injects the real endpoint into Claude
  Code and Codex and asserts the model calls `rein__echo`:

  ```text
  cargo test -p rein-daemon --test integration e2e_mcp:: -- --ignored --nocapture
  ```

## Claude Code's MCP config file

Claude Code reads its MCP servers from a temporary file that contains the hub's bearer token.
rein removes the file when the session ends. On Linux and macOS, rein uses a `0600` file in
`rein-claude-<uid>`, a `0700` folder in the system temp folder. On Windows, rein checks that
your account owns `%TEMP%\rein-claude` and restricts access to your account.

If rein cannot verify or write the folder, it logs a warning and creates the file directly in
the system temp folder. On Windows, the file then inherits the permissions of `%TEMP%`. Use a
private temp folder, especially if you sometimes run rein as administrator.

After a crash, the next session can clean up old copies. At most once an hour, rein checks both
locations for regular `rein-claude-mcp-*.json` files at least a day old that you own. Windows
checks the individual account SID and skips files and folders owned by a group such as
Administrators. Claude reads this file once at startup, so a running session no longer needs
a day-old copy.

When rein resumes a Claude conversation it sets `MCP_CONNECTION_NONBLOCKING=0` (unless you set it
yourself), so the first request waits for rein's tools instead of telling the model they
disconnected. A fresh session keeps the CLI's default.
