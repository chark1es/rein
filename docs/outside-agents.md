# Agents and MCP

rein is an MCP server in two directions. Agents rein runs get tools for the thread they are working
in. Agents rein did **not** start — Claude Code or Codex in your own terminal, and other local MCP
clients — can connect to the daemon over OAuth, once you approve a level, and work with your
projects and threads.

The token model behind both is [ADR-046](decisions.md).

## Outside agents are in Labs, off by default

Outside-agent access is not on until you turn it on: **Settings → Labs → Outside agents
(OAuth)**. While the switch is off:

- the OAuth and discovery routes (`/.well-known/oauth-*` and `/oauth/*`) answer **404**, so a
  client cannot discover or start a sign-in;
- an outside-agent bearer token is refused on `/mcp`, while rein's own sessions keep their tools;
- no sign-in request can be created;
- Settings → Sharing & access hides the outside-agent section and says the feature is in Labs.

Turning the switch off ends every outside-agent grant: every token family is revoked, and every
waiting sign-in is dropped. The setting and the revocations are one durable write, so a crash
cannot leave a grant that comes back when the switch is turned on again. Turning it back on does
not revive anything; each agent signs in again.

## Tools for agents rein runs

Every harness session is already given the hub endpoint and a bearer token minted for that one
session (ADR-006). The same token is bound to the session's thread, so the tools below act on
the calling thread. The optional grants described below extend what an agent can do.

| Tool | What it does |
|---|---|
| `link_pull_request` | Links a PR from the thread's workspace repository, after one forge read. |
| `unlink_pull_request` | Removes the link and stops watching it. |
| `list_thread_pull_requests` | The thread's links with their latest forge state. |
| `watch_pull_request` | Starts the two-minute PR watch; a change starts a turn in the thread. |
| `unwatch_pull_request` | Stops the watch; the link stays. |
| `thread_read` | Read saved messages and compact tool outcomes in this thread. `start` counts from 1, `count` defaults to 10 (maximum 20), and `offset` skips characters in the first entry. Each page returns up to 4,000 characters of redacted text. Pass `next` back as the arguments to continue. |
| `thread_status` | The thread's state and how many messages wait behind the running turn. |
| `list_forge_pull_requests` | Open, mine or review-requested PRs in the workspace repository. |
| `memory_search`, `memory_get` | Read rein's memory in the thread's own scopes: notes about the person, its project, and its own and its parents' legacy thread notes. A note is named by its handle (`m7k2q9`), id or a unique id prefix. Listed only while Settings → Labs → Memory is on ([memory.md](memory.md)). |
| `memory_remember`, `memory_update`, `memory_forget` | Save, correct or archive a note (ADR-240). Update and forget take the `revision` the agent read. Project notes are saved in use (a suggestion when the turn read external content); notes about the person, and changes to the person's own, pinned or accepted notes, become suggestions they review; another thread's change within 7 days makes a conflict pair. |
| `request_secret` | Asks the person for one or more values in a private card in the thread and waits; answers with owner-only file paths, never the values ([secrets.md](secrets.md), ADR-151). Not offered to outside agents. |

`link_pull_request` names a repository only when the workspace has more than one forge remote;
otherwise it uses the one remote. A failed forge read is reported as exactly that, never cached as
a state.

Tools are listed only to sessions that have a thread and whose harness switch is on. Settings →
**Sharing & access** shows one switch per harness. Turning a switch off hides the tools from new
sessions and refuses direct calls from live ones. The switch is stored in
`mcp-agent-tools.json` in the data directory; a missing entry means enabled.

### Optional tools for agents in your own threads

Open **Settings → Sharing & access → What agents may also do** on the computer where the
thread runs. Each switch starts off. Enable the harness as well. These grants are powerful.
For example, an agent with access to pull request actions can merge code using the connected
account without another prompt.

Only a full-access turn in a local top-level thread you started can call these tools. Outside
agents, subagents, agent-launched threads, side chats and turns held by workflows cannot use
the switches. The daemon checks the caller and the switch again on each call. Turning off a
switch prevents further calls. It cannot undo an action already sent to a forge or another
computer.

| Switch | What it allows |
| --- | --- |
| Act on pull requests and CI | Read, create, edit, link, review and merge [pull requests](forges.md#pull-request-actions) in the workspace repository. Inspect logs and rerun checks. |
| Work with other threads | Find, read and launch top-level threads. Send a message, wait or interrupt. Manage queues, groups and settings, answer questions, fork, merge back and send attachments. Stop a Claude workflow. |
| Manage projects | Register a folder, initialize or clone a repository, edit project defaults and unregister a project. Removing a project keeps the files. |
| Manage this computer and MCP servers | Read machine identity and load, change preferences and list linked machines. Pairing, unlinking and MCP server changes also require your approval. |
| Move and import threads | Inspect checkouts, move to a worktree, [hand off a thread](thread-move.md) or [import a session](import.md). Moving a different thread also needs **Work with other threads**. |
| Change the app’s appearance | Read and change the theme and sidebar on a connected app. |
| Manage home screen widgets | Publish, change and remove phone widgets. Anyone looking at your home screen may see them. |
| Work with issues | Read, file, comment on, link and change the state of [issues](forges.md#issue-tools-for-agents). |
| Manage workflows | Start, inspect, signal, resume, withdraw and cancel [workflows](workflows.md). Read and edit workflow storage. Turn on Workflows in Labs first. |
| Council review | Send work to the [panel you choose](mcp.md#council-review) and get a verdict with each reviewer's score and feedback. |

**Coordinating work.** Start with `threads_list` or `threads_search`. For another computer to
share summaries, it must enable the same switch. An agent can answer a local question using
`thread_question_answer`. This does not approve a tool, grant a permission or answer a question
on a different computer.

**Following a particular turn.** Keep the turn ID from a send and pass it to `threads_wait`.
A later prompt can start before the wait returns. To wait for the whole thread and its
delegated work, request `include_background`. A timeout returns without stopping the work.

**Sending files.** Start with `attachment_upload_begin`, send chunks with
`attachment_upload_chunk`, then use `attachment_send` or `attachment_discard`. If delivery is
uncertain, retry with the same target thread, text and upload IDs. The daemon uses those
values to identify a repeat delivery.

## Outside agents

An outside agent connects to:

```text
http://127.0.0.1:<port>/mcp
```

The URL is on Settings → Sharing & access with a **Copy MCP URL** button. It names a socket that
really serves sign-in, which is always a loopback listener: the primary `--bind` when it is a
loopback address (`[::1]` for an IPv6 bind), or a loopback extra bind when the primary is a wildcard
or LAN address. A wildcard bind on its own serves the hub's `/mcp` to harnesses on this machine, but
it is not a loopback listener, so outside agents are unavailable there; a primary bound only to one
LAN address with no loopback extra bind has no path either. In both cases the page says **Outside
agents need a loopback listener** instead of printing an address whose socket serves no sign-in.

The OAuth routes stay on the loopback listener: their redirect must finish on `https` or a
localhost address. The MCP endpoint carries a bearer token, so it is never served to a network
peer. A non-loopback bind mounts `/mcp` behind the same guard, which lets a harness session on this
machine keep its tools while a request from another machine is refused; a concrete LAN bind without
a loopback socket has no such path. A request through a loopback socket is also refused unless its
peer address is this machine and its `Host` is a loopback name; the header is the client's claim,
the socket is not.

### Sign in

The daemon is its own OAuth 2.1 authorization server:

- `GET /.well-known/oauth-authorization-server` — endpoints and supported methods;
- `GET /.well-known/oauth-protected-resource` — the `/mcp` resource;
- `POST /oauth/register` — dynamic client registration (public clients, no secret);
- `GET /oauth/authorize` — the page the client's browser opens;
- `GET /oauth/authorize/pending` — the page's own navigation once the person answered;
- `POST /oauth/token` — authorization code with PKCE (S256) and refresh tokens;
- `POST /oauth/revoke` — revocation.

There is no unauthenticated approve endpoint. The client's browser cannot grant anything: the
person answers the request inside rein.

Redirect URIs are admitted only when they are `https`, or plain `http` to `localhost`,
`127.0.0.1` or `[::1]`, with no embedded credential and no fragment. Everything else is refused at
registration, before a browser is sent anywhere. A token request may omit `redirect_uri` (PKCE
binds the exchange); when it sends one, it must match the authorization request exactly. RFC 8707
`resource` is one binding on every path: a client that omits it is bound to this daemon's own
`/mcp` audience rather than to "any", the exchange must name exactly what the code was approved
for, a refresh must name the same audience even when it omits the parameter, and `/mcp` refuses a
token that has no audience or a different one. A mismatch is `invalid_target` before a code is
spent.

For Claude Code:

```sh
claude mcp add --transport http rein http://127.0.0.1:<port>/mcp
claude mcp login rein
```

For Codex:

```sh
codex mcp add rein --url http://127.0.0.1:<port>/mcp
codex mcp login rein
```

The first request without a token answers `401` with a `WWW-Authenticate` header pointing at the
protected-resource metadata, so a client that supports OAuth discovers the rest.

### Approving a sign-in

The authorize page names the client, labels that name **unverified (the app chose it)**, shows the
exact callback origin the browser will return to, and says: approve this in rein. It never offers a
level and has no form.

Open rein → Settings → Sharing & access. The request is listed under **Waiting for you** with the
same callback. Pick one of:

- **Read only** — list projects, threads, providers and models, and read a thread.
- **Supervised** — read, and start or message threads. Every thread it starts runs at
  `approval_required`, and every message it sends carries that ceiling with it.
- **Full access** — read, start and message threads at the mode the call asks for.

Nothing is preselected: Supervised and Full access need an explicit choice. The browser then
follows the answer to the callback on its own, so no form ever posts to another site.

Answering without a level is refused. The level is written into the grant and checked again on
every tool call, so a client cannot call a write tool by guessing its name.

Only approve a sign-in you just started. A hostile page cannot approve one for you either: the
daemon refuses an `Origin` that is not its own exact `scheme://host:port` (another loopback port is
still another site), a `Sec-Fetch-Site` other than `same-origin` or `none` (so `same-site` is
refused too) and any `Host` that is not loopback. The sign-in list itself is bounded: at most three
requests per client and sixteen in total wait for you at once, and a request that this check refuses
never spends a rate-limit hit.

### Tokens

- Access tokens last **one hour**; refresh tokens last **thirty days** and rotate on every use. A
  grant is live while **any** token in its family is: a watch or a parked prompt does not die when
  the one-hour access token expires if the refresh token is still live.
- **Full access has a 24-hour ceiling.** A Full-access sign-in may not be renewed past 24 hours from
  approval: every token it issues expires at most then, a later refresh is refused, and the whole
  family is revoked. The person approves a fresh sign-in if they still want it. Read-only and
  supervised grants keep the ordinary refresh lifetime.
- The grant's level lives on the sign-in (the token family), not on an individual token, and is read
  again on every request. Lowering a family's level therefore applies to tokens already issued.
- Both are random 256-bit values with a recognisable prefix (`rein_at_`, `rein_rt_`).
- Only a BLAKE3 digest is written to `outside_agents.json`; a copy of the file is not a copy of the
  credentials. No token is ever logged or returned in a tool result. An approval's redirect carries
  the one-time code, so it is kept in memory only: the store file never contains a live code, and a
  restart asks the browser to start the sign-in again instead of replaying one.
- Revoking an agent in Settings → Sharing & access marks every token in its family revoked, deletes
  its codes and pending approvals, and frees its registration slot (so the next agent can register
  once the cap is reached). The answer comes only after the file is on disk, so a restart cannot
  resurrect the grant. The next request gets `401`; a revocation that could not be saved reports an
  error rather than success.
- A replayed authorization code revokes the tokens it issued, and a replayed rotated refresh token
  revokes its whole family: either one means two parties hold the same credential. A spent code's
  record is kept while its family is live, so a replay after the code's own ten-minute lifetime is
  still recognised as a replay and still revokes the family; a revocation that could not be
  written is reported, not swallowed.
- If `outside_agents.json` is damaged, the daemon quarantines it as
  `outside_agents.corrupt-<time>.json`, starts with no grants, and logs a warning. Agents reconnect by
  signing in again. One that a newer rein wrote waits as `outside_agents.unread.json`, and that rein
  takes it back unless something was saved meanwhile (ADR-262).
- Registration is capped and unused registrations expire after a day. The unauthenticated OAuth
  endpoints — registration, authorize, the token endpoint and revocation — have an aggregate rate
  limit checked before the body is read, and `DELETE /mcp` shares it, because that is the other way
  to end a grant. The per-client buckets are keyed only on identifiers the daemon has registered —
  a flood of random values grows nothing.
- A revoke with a token that names no family answers at once. It used to take the admission write
  gate before looking the token up, so anyone could serialize every outside call behind made-up
  tokens; now the family is looked up read-only first, the gate is taken only when one exists, and
  the lookup is repeated under the gate.

### What an outside agent can call

| Tool | Level |
|---|---|
| `list_projects` | read |
| `list_threads` | read |
| `get_thread` | read |
| `list_providers` | read (harnesses, models recent threads used, proxy models) |
| `start_thread` | supervised, full |
| `send_thread_message` | supervised, full |
| `memory_search`, `memory_get`, `memory_list`, `memory_context` | read; notes about the person plus the registered project named by `project_id`, while Labs → Memory is on. `memory_get` takes a `ref` (handle, id or id prefix; `id` still works) |
| `memory_remember` | supervised, full; always saved as a suggestion the person accepts or rejects |

`start_thread` needs a project id or an absolute workspace, plus a harness and a model from
`list_providers`. It never creates a worktree. A thread it starts cannot run with more permission
than its grant allows: a supervised grant always starts at `approval_required`, and a message it
sends to an existing thread is clamped to that mode for the turn without changing the person's own
thread setting. There is no tool that stops the person's work: stopping a turn stays in rein.

The grant is a `(client, token family, ceiling)` triple, and every piece of work that can start a
turn later carries it: a queued message, a prompt parked by a provider limit, the resume schedule, a
PR watch, the wake that watch causes, and a delegated child. The triple is stored durably where the
work waits, and delivery re-checks the exact token family before anything reaches the harness: a
revoked family means the turn fails with a plain explanation and no session is started, including
after a restart. A child inherits the calling turn's triple and can never run wider than it, so a
supervised turn cannot delegate its way to full access. The ceiling belongs to the work, not to
whichever dispatch is active: a supervised `start_thread` attaches it to the first prompt as well as
to the thread's mode, so raising the mode while that first prompt runs changes the live session only
as far as the ceiling allows and the person's next turn gets the new mode.

A tool call binds the turn that was running when its MCP request arrived, not whichever turn is
active when the tool finishes its own setup. A delegation or a watch created by a slow tool call
therefore inherits that turn's grant even if the turn ended and another (perhaps the person's
full-access) turn started meanwhile. The grant and the turn are captured at admission and carried
through.

A turn stopped by a provider limit stores the ceiling and the grant on the resume schedule itself, in
the same write that arms it, so the resume runs under them even if the daemon stopped before
anything else was recorded. A PR watch created inside a supervised turn keeps the exact token family
and the ceiling: every wake asks whether that family is still live (a revoked family starts nothing
and ends the watch) and starts at most at the ceiling. The wake turn itself carries the same triple,
so a watch it re-creates keeps the grant rather than clearing it. A watch is durable: its PR, thread
and triple are stored with the journal, so a restart restores the watch and never recreates it
without the grant. Those journal writes are serialized, so a snapshot taken before a watch ended
cannot land after the newer one and bring that watch back on restart. A live mode switch, a prompt
dispatch and a resume's session selection share one per-thread gate, so a switch that has already
applied full access to the session cannot be read as the old setting by an incoming supervised
message or an auto-resume.

Revoking an agent is ordered against everything already admitted under its grant. An MCP request
holds a shared admission gate for its whole answer, and a prompt write (from a queued message, a
parked prompt or a resume) registers itself before the adapter call; the revoke takes the exclusive
side and waits for both. Every revoke path is the same one: Settings → Revoke, `POST /oauth/revoke`
and `DELETE /mcp`. When any of them returns, no admitted call and no in-flight prompt under that
family is still reaching an agent. A turn that already delivered its prompt may finish, but its
harness session loses the tool token at revocation, so it cannot call rein's tools any more.

Only a session with a turn in flight under the revoked family loses its token. A session that last
delivered that family's turn but is idle keeps its token: its next turn belongs to another, live
grant or is the person's own, and ending an unrelated grant must not leave that turn without rein's
tools. A session that *did* lose its token cannot be handed another one — the harness reads it at
start — so its next turn starts a fresh session, which mints a fresh token; the provider
conversation is resumed as usual.

`thread_status`, `start_thread`, `list_threads` and `get_thread` share one redactor. A thread's
title is redacted before the 80-character cut, so the journal never stores a credential or a
fragment of one, and the same redactor also removes a partial owner-token prefix left by an older
stored title. Guest links (`/guest/<token>`) are redacted too: a guest link is a bearer credential
in a URL.

An outside agent never sees the person's own upstream MCP servers; it sees only this tool set.

Both MCP endpoints accept one JSON-RPC message per request. A batch is refused, and a request whose
`Origin` is another site is refused, so one scope check and one rate-limit hit always belong to one
call.

`get_thread` and `list_threads` redact credentials before they build either output form, including
the thread title (which is the first line of the person's first prompt): the daemon's own access
token, `rein_`-prefixed tokens, and the forge token shapes rein already recognises (`ghp_`,
`glpat-`, `ATATT` and the rest).

## Removal

Settings → Sharing & access lists connected agents with their level, when they last used a token
and when the sign-in expires. **Revoke** cuts off future work at once: a queued message, a parked
prompt, a watch wake or a delegated child starts nothing after it, and a call already admitted under
the grant cannot still be writing when Revoke returns. A turn that is already running finishes
first, but its session loses the tool token; see
[Known limitations](#known-limitations).

## Relay

The Connect relay carries the daemon's Noise transport (ADR-018/031), not an HTTP MCP endpoint, so
this phase offers the copied URL only on the local machine. A hosted agent needs a future HTTP
route on the relay; the UI does not pretend one exists: when rein is open as a remote client, the
Copy button is not shown and the page says the URL is the loopback address of the other computer
and cannot be reached by an agent on the internet yet.

## Known limitations

- A turn that has already delivered its prompt keeps running when its grant's family is revoked or
  the Labs switch is turned off. Its session loses the tool token, so it can no longer call rein's
  tools, but the harness itself is not stopped: only the next delivery is refused. The next turn
  starts a fresh session, so it has rein's tools again.
- A grant's level cannot be changed from Settings yet. The level is stored with the family and is
  read again on every request, so a future level change applies at once; today the way to change it
  is to revoke the grant and sign in again.
- A re-watch cannot bring back a watch whose family was revoked.
- On a wildcard or LAN-only bind, outside agents cannot sign in: there is no loopback listener for
  the OAuth routes.

## Tests

- `crates/rein-daemon/tests/integration/mcp_server.rs` boots a real daemon: a FakeHarness session receives the
  thread-bound token; the hub lists and calls the tools; OAuth registration, PKCE (including a
  rejected `plain` challenge), the sign-in answered over the protocol, the page's redirect shape,
  level enforcement, aggregate and per-client rate limits, revocation, hashed storage and the
  protocol operations are exercised; approval without an owner session, a cross-site `Origin`, a
  page on another loopback port, `same-site`, a rebinding `Host`, a non-loopback listener, a foreign
  `resource`, a resource named at the token endpoint, a JSON-RPC batch, a supervised ceiling raised
  after queueing, refresh rotation, redacted titles and tool output, and a revocation that cannot be
  saved are proved; and the PR-link tools run against a scripted forge. It also proves that a watch
  binds the turn that admitted it, that a delegation does the same, that a revoke waits for an
  admitted call and for an in-flight prompt write, that the Settings revoke and Labs-off switch wait
  the same way through the protocol surface, that a garbage token answers without waiting, that
  `DELETE /mcp` spends the aggregate bucket, that an idle revoke leaves another grant's next turn
  its tools, that a running turn's dropped session gets a fresh token on its next turn, and that the
  outside tool list has no `stop_thread`.
- Unit tests in `crates/rein-daemon/src/mcp_server/` cover redirect allow-listing, PKCE vectors,
  expiry, one-time codes, replay revocation, resource binding at the token endpoint, the
  revocation-versus-use race, a revocation freeing its registration slot, an approval never writing
  its code to disk, sign-in caps, registration caps, the bounded rate limiter, quarantine of an
  unreadable store, the directory fsync after a rename, the Full-access 24-hour ceiling, a level
  re-read at admission, a rotated refresh record kept for its live family, and the page having no
  form.
- `crates/rein-daemon/src/threads.rs` covers the ceiling through a capped turn, across a mode change,
  on a reused session, and through a usage limit and restart.
- `apps/ui/src/features/access/` covers the Sharing & access list, the waiting sign-in (unverified
  name, callback origin, no preselected level), copy, revoke, and the remote-copy explanation.
