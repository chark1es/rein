# Provider catalog and the ACP registry

Besides its four built-in harnesses, rein knows how to run six more coding agents by name: **GitHub
Copilot, Cursor, Kiro, Pi, Muse Code and fx**. It can also install agents from the public
[ACP registry](https://agentclientprotocol.com/get-started/registry). Both are under **Settings →
Harnesses → More coding agents**.

Copilot, Cursor and Muse each have two entries. Choose the SDK to use the vendor's native API or
choose the CLI to use its ACP server. Kiro and fx use their own extensions to ACP. Pi uses
[RPC mode](#pi). All of these agents appear in **New thread**, the subagent picker and harness switching.
Each instance keeps its own command, models, permission levels and conversation history.

## Vendor SDKs

| Entry | Package | Permission levels |
|---|---|---|
| [GitHub Copilot SDK](providers/copilot.md) | `@microsoft/copilot-sdk@2.0.16` | Approval required, Full access |
| [Cursor SDK](providers/cursor.md) | `@cursor/sdk@1.7.0` | Plan, Full access |
| [Muse Code SDK](providers/muse.md) | `@muse-code/sdk@1.4.6` | Auto-accept edits, Full access |

1. Install Node.js 22.13 or later and npm on the computer running the daemon. For Muse, install
   the Muse Code CLI 1.4.8 or later there too.
2. Under **More coding agents**, run the install command shown for your SDK in a terminal on that
   computer. It pins the package in the daemon's data directory under `provider-sdk/<id>`. Keep
   optional dependencies installed as these include native binaries. Installing can run vendor code.
3. Choose **Refresh** and then **Add**. Follow the sign-in instructions for that SDK, then choose
   **Check** to read its models. Cursor's SDK uses its own account setup.
4. Select the new entry for a thread. Existing CLI instances keep their commands. A CLI session id
   cannot be used to resume an SDK conversation.

The daemon supplies a small Node program for each SDK. Each session gets its own process. The
program uses Rein's ACP transport to carry model selection, permissions, tools, streaming output
and cancellation. It checks the installed package version before loading the driver. After an
update, Settings shows the new install command if your package no longer matches.

## Command-line providers

| Agent | Command | Permission levels in rein | How rein sets the level |
|---|---|---|---|
| GitHub Copilot | `copilot --acp` | Approval required, Full access | session option `allow_all`: `off`, `on` |
| Cursor | `cursor-agent acp` | Plan, Full access | session mode: `plan`, `agent` |
| Kiro | `kiro-cli acp --agent-engine=v3 --auth-method=cli` | Approval required, Full access | session option `autopilot`: `off`, `on` |
| Pi | `pi --mode rpc` | Full access | none: Pi has no approvals |
| Muse Code | `muse acp` | Approval required, Full access | session mode: `promptUnmatched`, `allowAll` |
| fx | `fx acp` | Approval required, Full access | `--permission-mode ask` or `full-access` at launch |

**Add** stores that command as a local ACP agent and runs nothing. rein doesn't sign in for you: each
row shows the command to run in a terminal. After that, choose **Check** to read the agent's models.

The sign-in command names the program your agent starts. An install from the registry isn't on `PATH`,
so its command has the whole path, with `node` before it where rein starts a script through Node.js. A
path with spaces or other special characters is quoted for your shell. On Windows such a command starts
with `&` and is for PowerShell, and the row says so.

- With several agents of one kind, the row shows the command for the first one whose program is here.
- For an agent you start another way, such as with `npx`, it shows the vendor's own command.
- The command doesn't include the agent's variables. If one of them changes where the agent keeps its
  sign-in, set it in the terminal too.

An agent is recognised by what it runs, not by a label. A `copilot --acp` or `npx pi-acp` you
configured yourself gets the same treatment, and editing the command to something else ends it. A
command called `pi` counts as Pi only with `--mode rpc` in its arguments.

### Why the permission level needs its own rules

ACP leaves the meaning of a "mode" to each agent, and rein's shared table of mode ids misreads these:

- **Kiro**'s modes are personas (`vibe`, `spec`, `plan`…). A session starts with autopilot **on**.
- **pi-acp** lists thinking levels as modes.
- **fx**'s `auto` is a reviewed mode, not full access. A mode set during a session is also saved to
  `~/.fx/settings.json` as your default for every later fx run, so rein uses the launch flag, which
  applies to that process only.
- **Copilot**'s mode ids are URLs, and its permission level is a separate option.
- **Muse**'s own model answers permission requests unless `MUSE_DISABLE_APPROVAL_JUDGE=1` is set. rein
  sets it, so requests reach you.

For these agents rein fails closed. If a session doesn't offer the level the thread asks for, for
example with an older version, the thread doesn't start and says which levels it can use.

### Limits

- **Copilot**: GitHub calls its ACP server a public preview. Copilot's **Assisted** level (a model
  approves what it judges safe) and its plan and autopilot modes aren't offered.
- **Cursor**: Approval required isn't offered. Over ACP, Cursor decides by itself what to ask about,
  and there are reports of edits in `agent` mode without a permission request. The registry still
  publishes `cursor-agent acp`, but Cursor's ACP page now redirects to Grok Build's documentation, so
  the vendor's description could not be checked. On Windows the registry's program is a `.cmd`
  script, which rein doesn't run.
- **Kiro**: choose personas in Kiro. The V2 engine has no supervised level over ACP, so rein asks for V3.
- **Pi**: Pi never asks before it acts, so only Full access is offered, and a thread in any other level
  doesn't start. See [Pi](#pi) for the rest.
- **Muse**: ACP is experimental and switched on with `MUSE_EXPERIMENTAL_ACP=on`. Muse's sandbox stays
  on in Full access; turning it off is a launch flag rein doesn't use.
- **fx**: not in the registry, and not available for Windows. A permission change starts with the next
  message. When fx advertises its providers, **Check** lists the models it can reach across them.
  See [Kiro and fx](providers/kiro-fx.md) for details on model selection and running turns.

### Pi

rein starts Pi's own command, `pi --mode rpc`, and follows its documented
[RPC protocol](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/rpc.md). It
needs **Pi 0.99 or later**; an older one is refused with a message to update it.

- **Models and thinking.** The picker lists the models Pi has credentials for, as `provider/model`, and
  the thinking levels of the chosen model. rein changes them for the session only, not your Pi
  defaults. `default` leaves the choice to Pi.
- **Resume.** Pi saves its own sessions, and rein continues a thread's with `--session-id`. If Pi no
  longer has it in that folder, the message continues on a fresh session with the thread's history.
  rein checks Pi's session ID when a turn ends so a switch made by an extension survives a restart.
  rein chooses the session, so `--session`, `--continue`, `--resume` and `--fork` are refused in the
  agent's arguments. With `--no-session` every restart is a fresh session.
- **Stop** clears what is queued in Pi and aborts the run; the process stays. A message sent during a turn
  stops that turn and starts the next one.
- **A turn ends when Pi settles**, after its own retries and compactions. Its usage and cost are the sum
  of every model request in it.
- **`/compact`** runs Pi's compaction, with an optional focus. Extension commands, prompt templates and
  skills are in the `/` menu. Pi's other terminal commands, such as `/login`, aren't.
- **Closing a thread's session** closes Pi's input and asks it to exit. If it is still there after five
  seconds, rein ends it and everything it started.

What doesn't work with Pi:

- **Questions from extensions.** A dialog an extension opens is dismissed, which a confirmation reads as
  "no", and the thread says so. An extension that asks before a tool runs therefore blocks it.
- **rein's own tools.** Pi's RPC mode has no way to pass it an MCP server, so a Pi thread can't use rein's
  MCP tools. MCP servers in Pi's own configuration work.
- **Project files Pi hasn't been told to trust.** RPC mode can't ask, so Pi skips a project's `.pi`
  folder until you trust it with `/trust` in a terminal. rein doesn't answer for you.
- **Usage limits** aren't recognised, so a limited turn fails with Pi's message and doesn't resume by
  itself.
- **`pi.cmd` on Windows.** npm installs Pi as a script, which rein doesn't run. Add a local ACP agent with
  the command `node` and the arguments `<npm folder>\node_modules\@earendil-works\pi-coding-agent\dist\bundle\cli.js`,
  `--mode` and `rpc`.

`pi auth login <provider>` signs in from a terminal with Pi 1.5.1 or later. In an older one, run `pi` and
type `/login`.

**The `pi-acp` bridge.** [`pi-acp`](https://github.com/svkozak/pi-acp) is a community ACP adapter over
the same RPC mode. An agent you added with it, or install from the registry, still runs through ACP and
in Full access only. It isn't changed to the direct connection, and Settings lists Pi as not added
beside it. Its sessions don't carry over to a Pi agent you add.

### Sources

The launch lines and option ids come from the ACP registry's entries,
[GitHub's ACP reference](https://docs.github.com/en/copilot/reference/copilot-cli-reference/acp-server),
[Kiro's ACP page](https://kiro.dev/docs/cli/acp/), [fx's ACP page](https://fx.sh/docs/using-fx/acp),
[Muse Code's documentation](https://dev.meta.ai/docs/muse-code) and the pi-acp README. Pi's commands and
events come from its [documentation](https://github.com/earendil-works/pi/tree/main/packages/coding-agent/docs)
and source at version 1.12.0. The ids of
Copilot's `allow_all`, Cursor's modes, Kiro's `autopilot` and Muse's modes are not in vendor
documentation: they come from published recordings and integrations of those agents. rein's code has
not been run against the real agents. Choose **Check** after an agent updates.

## Installing from the registry

**Browse ACP registry** lists the public registry. rein reads it only when you open the list or an
install. Anyone can publish there, and rein doesn't review the entries.

1. **Review install** asks the computer what an install would do. Nothing is downloaded.
2. The next step shows the publisher, version and license, the exact download address or package, its
   checksum, the commands rein would run, the folder, and the program, arguments and variables a
   thread would start. For an update, it also names the saved variables the agent keeps, without
   their values.
3. **Install and add** carries out exactly that plan. A plan works once and for 30 minutes. If the
   registry changes in between, the plan doesn't. If you edit or remove the agent before the install
   ends, or another agent takes its id, the install is refused, your configuration stays as it is,
   and you review it again.

Both steps need admin access to the computer. An agent can't ask for either: they are requests of
your own paired devices, not tools.

| The registry lists | rein |
|---|---|
| a program for this system | downloads it over HTTPS (at most 1 GB), checks its SHA-256 when the registry gives one, and unpacks `.tar.gz`, `.zip` or a bare program |
| an npm package | runs `npm install --prefix <folder> <package>@<version>` |
| a Python package | runs `uv venv` and `uv pip install <package>==<version>` in the folder |

The publisher's program is preferred, then npm, then Python. npm and uv must already be on the
computer. Packages can run code while they install, and a program without a checksum can't be checked;
the dialog says so in both cases.

rein refuses:

- a package without an exact version;
- an address that isn't HTTPS;
- an archive format it can't unpack, or one that writes outside its folder;
- a program path outside the folder;
- a Windows `.cmd` or `.bat` program, because its arguments would be read again by `cmd.exe`.

Installs live in `acp-registry/<id>/<version>-<tag>` in the daemon's data directory. An update installs
beside the old version and keeps your display name, working directory and the variables you set. The old
version is removed the next time the daemon starts, so a running thread keeps its files. Removing the
agent from Settings leaves its folder there. rein doesn't update registry agents by itself: open the
registry and choose **Review update**.

An update decides what the agent starts with when you review it:

- **Variables you added or changed** are kept, and win over the publisher's. The dialog shows only
  their names, because a value can be a credential.
- **Variables an earlier install set and you left alone** take the new version's values, or go away if
  it no longer sets them. A default you removed comes back if the new version still sets it.
- **On Windows** names that differ only in case are one variable, so your `Api_Key` also wins over a
  publisher's `API_KEY`.
- **Arguments** are always the new version's. Any you edited are replaced, and the dialog says so.

rein remembers which variables an install set by itself. For an agent installed before it did, every
saved variable counts as yours and is kept, including old defaults; remove those under Local coding
agents if you don't want them.

If your administrator doesn't allow your own agents, plans and installs are refused.

## Protocol

| Request | Scope | Answer |
|---|---|---|
| `ListProviderCatalog` | view | Each known agent: its configuration, whether its commands are here, its levels and limits. Starts nothing. |
| `ListAcpRegistry` | admin | The registry as it applies to this computer. Read at most every five minutes, or on `refresh`. |
| `PlanAcpRegistryInstall` | admin | What installing one agent would do, and the `confirmation` that names it. In `env`, `NAME=value` is a variable the install sets, and `NAME` alone is a saved one an update keeps. |
| `InstallAcpRegistryAgent` | admin | Carries out the named plan and answers with the added or updated agent. `Conflict` when the plan is used up or the agent's configuration changed since. |

An older daemon doesn't know these requests, and the section isn't shown for it.
