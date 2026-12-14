# Secrets

rein keeps credentials out of its own settings and out of your threads in two ways:

- **Secret references.** Write `op://vault/item/field` instead of a token, and rein reads it from
  1Password when the process that needs it starts.
- **Secret cards.** When an agent needs a value only you have, it asks in a private card in its
  thread. What you type goes to a file that only that agent's commands can read, and never into
  the conversation.

The design is [ADR-151](decisions.md#adr-151-secret-references-are-read-at-start-and-secret-cards-deliver-to-owner-only-files).
It follows T3 Code's secrets feature, in rein's terms.

## Secret references

### Where they work

A value that starts with `op://` is a reference in:

- an MCP server's **environment variables** (stdio servers) and **headers** (HTTP and SSE servers),
  on the MCP page or through the protocol ([mcp.md](mcp.md));
- an ACP agent's **environment variables** ([acp.md](acp.md)).

Write the reference whole, for example `op://Private/GitHub/token` or
`op://dev/db/admin/password?attribute=otp`. rein checks the shape when you save: three or four
names (vault, item, optional section, field) of letters, digits, spaces, `.`, `_` and `-`, and an
optional `?attribute=value`. Use an item's id when its title has other characters. A reference
1Password could never read is refused at once, not at the next start.

### What happens at start

The reference is what rein stores (in the keychain or the encrypted `mcp-secrets` file, like any
MCP value), never the value it points to. When a stdio MCP server starts, an HTTP MCP server
connects, an ACP agent starts or is probed, the daemon runs:

```text
op --cache=false read --no-newline op://vault/item/field
```

with the daemon's own environment, and passes the value straight to that process. It lives in the
daemon's memory only:

- not in `mcp.db`, the journal, a log line or the protocol;
- not in the ACP agent's fingerprint, which names the reference, so a rotated value never resets a
  thread's resume id.

A value read once is reused for ten minutes, so a server that restarts does not ask the 1Password
app again each time. A failed read is remembered for two minutes, so a server retrying its start
does not raise a new 1Password prompt on every try; opening **Settings → Secrets** or testing a
reference there clears it. A read that takes longer than 45 seconds fails.

### When a read fails

The process does not start, and the error says what failed and names the reference, never a value
and never what `op` printed:

| Error | What to do |
| --- | --- |
| the 1Password CLI (op) is not installed on this computer | [Install `op`](https://developer.1password.com/docs/cli/get-started/) on the computer that runs the server or agent. |
| op is not signed in | Unlock the 1Password app, or run `op signin`, or give the daemon a service account (below). |
| the 1Password app did not approve the request | Approve the prompt on that computer and start again. |
| that vault, item or field does not exist, or this account cannot see it | Check the reference, or use the item's id. |
| the 1Password Connect server did not answer | Check `OP_CONNECT_HOST`. |
| both OP_SERVICE_ACCOUNT_TOKEN and OP_CONNECT_HOST are set | Set only one. |
| the field is empty | Fill it in 1Password. |

An MCP server shows the error as its status on the MCP page. A thread on an ACP agent shows it as
the turn's error, with "Check it in Settings → Secrets, then send the message again".

### Signing in: the app, a service account or Connect

`op` reads the daemon's environment, so it signs in the way 1Password documents:

- **The 1Password app** (desktop computers): turn on *Integrate with 1Password CLI* in the app. The
  first read may ask you to approve rein in the app.
- **A service account** (headless computers, servers, WSL): create one in 1Password with read access
  to only the vaults agents may use, and give the daemon `OP_SERVICE_ACCOUNT_TOKEN`.
- **1Password Connect**: give the daemon `OP_CONNECT_HOST` and `OP_CONNECT_TOKEN`. Do not also set
  `OP_SERVICE_ACCOUNT_TOKEN`.

`OP_ACCOUNT` picks an account when `op` knows several.

Put these in the environment the daemon runs with: for the background service, an
`Environment=` line in a systemd drop-in (`systemctl --user edit reind`) on Linux, the launchd
plist's `EnvironmentVariables` on macOS, or a user environment variable on Windows; then restart
the daemon. **Agents rein runs inherit the daemon's environment**, so they can read any vault the
token can: grant only the vaults you are comfortable exposing to agents.

### Settings → Secrets

Shows, for the computer in front:

- whether `op` is installed, and its version;
- how it signs in (the app, a service account, Connect, or both set);
- whether it is signed in, and to which account (Connect has no sign-in check; test a reference);
- **Test a reference**: reads one reference once on that computer and says whether 1Password
  returned a value. The value is never sent to the device you are on.

Reading the status never asks the 1Password app to approve anything. A computer whose daemon is
older says to update rein there.

### Synced servers

When MCP servers sync between your computers ([mcp.md](mcp.md#sync-between-your-machines)), a
reference travels as the server's value, sealed like any other. Each computer then reads it with its
own `op`, so each one needs the CLI and a sign-in that can see that vault.

## Secret cards

### What an agent sees

Every harness session rein runs gets the `request_secret` tool on the `rein` MCP server, listed only
to sessions with a thread and not to outside agents ([outside-agents.md](outside-agents.md)):

| Argument | Meaning |
| --- | --- |
| `label` | The card's title, such as "GitHub webhook secret". |
| `reason` | What it is for and where to get it. |
| `url` | An `http(s)` page where the value can be found, shown as a link. |
| `placeholder` | A hint inside the input. |
| `fields` | Several values in one card (1 to 8), each `{name, label, placeholder?, secret?}`. `secret: false` shows what is typed (an email address). |
| `delivery` | Only `file`. |
| `timeout_ms` | How long the card waits: 1 second to 1 hour, 10 minutes by default. |
| `client_request_id` | A retry key: the same key in the same thread gets the same answer, without a second card. |

The call waits for the person. It answers with:

- `{"status": "saved", "file": "<path>"}`, or `{"status": "saved", "files": {"<name>": "<path>"}}`
  with `fields`. The agent reads the file inside a command (`gh auth login --with-token < "$FILE"`
  or `"$(cat "$FILE")"`) and never prints it.
- `{"status": "declined" | "cancelled" | "timed_out", "note": ...}`. The note tells the agent not to
  ask in chat, and to ask again only after a cancel or a timeout.

Claude Code is told to keep the tool loaded (`anthropic/alwaysLoad`), so it never hides it behind
its tool search and asks in chat instead.

### What you see

The card appears in the thread where the agent asked, on every device signed in to that computer,
desktop, phone and web: the label, the reason, a link when the agent gave one, one input per value
(masked, with a button to show it), **Decline** and **Save securely**. It says that the value goes
to a private file only this agent's commands can read, on the computer it runs on, for 24 hours,
and never appears in the thread.

A card counts as the agent asking for input: your phone gets the same "needs input" alert as for a
question (with the thread's title, never the card's text), and the computer's activity shows it
waiting for you.

Once it ends, the card becomes one quiet line: its label and **Saved for the agent**, **Declined**,
**No answer in time** or **Closed with the run**.

### Where the value goes

1. You type it on any of your devices. It travels in one request, `AnswerSecretRequest`, over the
   same end-to-end encrypted connection as the rest of the protocol; the relay cannot read it. A
   device needs the `approve` scope, the same as for answering an approval; guest links never see
   cards.
2. The computer trims surrounding whitespace, checks there is exactly one non-empty value per field
   (64 KiB at most each), and writes each to a new file in `<data_dir>/secret-files/`: the folder
   is `0700`, the file `0600` with a random 32-character name, created new (never through an
   existing path or link) and renamed into place once complete. On Windows the files take the data
   folder's permissions, which only your account can read.
3. Only then does the agent's call return, with the paths. If the agent stopped waiting meanwhile,
   the files are deleted and you are told.
4. The thread records the card and how it ended, never the value. Clients never store what you
   typed: not the thread store, a draft or the saved threads.

Files are deleted after 24 hours (checked every five minutes and at daemon start). Settings →
Secrets shows how many are live.

### Redaction

While a file lives, its value is removed from everything the agent's turn writes to the thread:
streamed text, finished messages and tool calls (summary, input and output) become `[redacted]`
before they are journaled or sent to any device. Outside agents reading a thread get the same.
The daemon reads live files back at start, so redaction survives a restart.

Limits: a value shorter than four characters is not redacted, since it would blank ordinary words
across every thread for a day; and a value the agent streams back split across two text chunks is
not found in either chunk while it streams, though the finished message it ends in is redacted
whole.

### Cancel and timeout

A card ends without a value when:

- you press **Decline** (`declined`);
- its time runs out (`timed_out`);
- the turn ends, you stop it, the agent drops its call, or the daemon restarts (`cancelled`).

An answer that arrives after that is refused with "this secret request is no longer waiting".

## What rein does differently from T3 Code

- **One delivery: a file.** T3 Code's default is a one-use `secretRef` for its own tools. rein has
  no tool that takes one, so offering it would hand the agent something nothing can use.
- **No provider list.** T3 Code configures 1Password accounts in Settings. rein uses `op`'s own
  account selection (`OP_ACCOUNT`, a service account or Connect) and a reference is simply a value
  that starts with `op://`.
- **No 1Password picker in a card**, and no reference fields elsewhere in Settings yet; the places
  above are where references work.

## Tests

- `crates/rein-mcp/src/references.rs`: reference grammar, the environment's sign-in mode, error
  classification, and reads through a fake `op` on disk (values, caching, failures, timeouts,
  status), all built at runtime.
- `crates/rein-daemon/src/secret_requests.rs`: answers checked before anything is written, `0600`
  files, a stopped agent, restart and expiry, retry keys.
- `crates/rein-daemon/tests/secret_requests.rs`: a real daemon and session token; the agent calls
  `request_secret` through the hub, the card is answered through the client protocol, the agent gets
  the file; the journal (WAL included), every other file in the data directory and the daemon's
  logs at `trace` are scanned for the value; an echo in the agent's reply is redacted; declined,
  timed-out, cancelled and retried cards.
- `apps/ui/src/features/secrets/*.dom.test.tsx` and `projection.secrets.test.ts`: the card, the
  Settings page and how cards fold into a thread.
