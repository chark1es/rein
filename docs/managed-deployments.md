# Managed deployments

An administrator can manage rein on a computer with one file. It sets defaults for some of rein's
settings and locks the ones it says are locked, limits which agents run, defines agents of its own,
and decides how rein updates. Without the file nothing changes.

Settings → General → About shows the connected computer's organization, locked settings,
managed agents and update restrictions. The summary keeps program paths, launch arguments,
environment variables and the update mirror address on that computer.

## The file

| System | Path |
| --- | --- |
| Linux, and inside each WSL distribution | `/etc/rein/managed-policy.json` |
| macOS | `/Library/Application Support/rein/managed-policy.json` |
| Windows | `Program Files\rein-policy\managed-policy.json` on the Windows drive |

The path is fixed. No flag, environment variable or setting names another one, because the person
the policy applies to could set it.

On Linux and macOS the file and every folder above it must be owned by root and must not be writable
by the group or by others. None of them may be a link. On NixOS, set a `mode` on the
`environment.etc` entry so it is a copy instead of a link. On Windows, the permissions of
`Program Files` protect the file. rein does not check them again.

The file must be readable by everyone who runs rein (mode `0644`), so **never put a secret in it**.

```json
{
  "schemaVersion": 1,
  "organization": "Example Corp",
  "supportUrl": "https://it.example.com/rein",
  "settings": {
    "network.access": { "value": false, "locked": true },
    "worktrees.branchPrefix": { "value": "acme/", "locked": false }
  },
  "providers": {
    "allowedDrivers": ["claude_code", "acp"],
    "allowUserInstances": false,
    "instances": [
      {
        "driver": "acp",
        "id": "review",
        "name": "Review agent",
        "command": "/opt/acme/bin/review-agent",
        "args": ["acp"],
        "env": { "REVIEW_TOKEN": "op://Engineering/review/token" }
      }
    ]
  },
  "updates": { "mode": "off" }
}
```

`schemaVersion` and `organization` are required. rein reads the file when it starts, so restart it
after a change: `reind service restart`, or quit and open the desktop app.

A file that is not trusted, not readable, not valid or has a key this version does not know stops
`reind serve`, `up`, `pair` and `update` with the reason, and turns the desktop app's updates off.
It is never treated as "no policy". `reind doctor` and `reind service` still run and log the
reason. Check a new policy on one computer first, and update rein before you use a newer key.

## Settings

Each entry has a `value` and `locked`.

- **`"locked": false`** replaces rein's own default. A value a person saves wins. rein's settings
  files hold every setting on their page, so a computer where that page was saved before the policy
  arrived keeps its values.
- **`"locked": true`** holds the value. Every change is refused with the organization's name, whether
  it comes from an app, a paired device, an agent's tool or a flag. What the person had saved is kept
  and applies again when the lock is lifted.

| Name | Value |
| --- | --- |
| `network.access` | `true` or `false`: direct access over the local network |
| `worktrees.location` | An absolute or `~/` path, or `null` for rein's own folder |
| `worktrees.branchPrefix` | Text; empty adds no prefix |
| `threads.autoSettleAfterDays` | 1 to 90, or `null` for never |
| `threads.settleOnMerge`, `threads.keepPullRequests` | `true` or `false` |
| `threads.continueAfterRestart`, `threads.suggestNextPrompt` | `true` or `false` |
| `threads.groups`, `threads.moves` | `true` or `false` |
| `git.forkPullRequests` | `true` or `false` |
| `agentTools.forgeActions`, `agentTools.issueActions` | `true` or `false` |
| `agentTools.threadCoordination`, `agentTools.threadMoves` | `true` or `false` |
| `agentTools.projectManagement`, `agentTools.environmentManagement` | `true` or `false` |
| `agentTools.appAppearance`, `agentTools.homeWidgets` | `true` or `false` |
| `agentTools.workflowActions`, `agentTools.councilReview` | `true` or `false` |

Locking `network.access` to false disables the LAN and Tailscale listeners.
The daemon refuses a non-loopback `--bind` at startup and ignores a non-loopback
`--extra-bind`. Loopback listeners and rein-connect remain available.

Locking `worktrees.branchPrefix` also selects the fixed style for generated
branch names. People can still edit naming instructions. A previously saved
semantic style returns when you remove the lock and restart the daemon.

## Agents

- **`allowedDrivers`** lists the only drivers that run: `claude_code`, `codex`, `opencode`,
  `antigravity` and `acp`. The others are missing from pickers and cannot start, continue, install,
  sign in or write titles through rein. Leave it out to allow all of them.
- **`drivers`** pins the program of a built-in agent: `claude_code`, `codex`, `opencode` or
  `antigravity`. See [below](#pinned-programs).
- **`instances`** defines [ACP agents](acp.md) that everyone on the computer gets. They cannot be
  edited or removed in rein. A person's agent with the same id is hidden while the policy has one.
  `workingDirectory` optionally names a fixed absolute folder. `op://` values are read by
  [1Password](secrets.md) for the person running rein.
- **`allowUserInstances`: `false`** hides people's own ACP agents and refuses new ones. An ACP agent
  is any command, so set this when `allowedDrivers` includes `acp` and is meant as a restriction.

### Pinned programs

Each built-in agent has one configuration, so it takes one entry here and no `id`. An agent without
an entry is found on the computer as before.

```json
"providers": {
  "allowedDrivers": ["claude_code"],
  "drivers": {
    "claude_code": {
      "path": "/opt/acme/bin/claude",
      "args": ["--settings=/etc/acme/claude.json"],
      "env": { "ANTHROPIC_BASE_URL": "https://gateway.example.com" }
    }
  }
}
```

- **`path`** is required and absolute. rein runs that file and no other copy. If it is missing or
  can't run, the agent does not start. Claude Code, Codex and OpenCode must also answer `--version`.
  On Windows it can't be a `.cmd` or `.bat` file.
- **`args`** go in front of rein's own arguments.
- **`env`** wins over what rein, a CLIProxyAPI profile or the person's environment sets.

Nothing is expanded: no shell, `~`, `$NAME` or `%NAME%`.

The pin covers sessions, version checks, model and command lists, account limits read by the CLI,
sign-in through rein, titles and other short texts Claude Code writes, and `reind doctor`. rein does
not install or update a pinned program. Do that with your own software management.

If `allowedDrivers` is set, it must include every pinned agent. rein refuses the policy when `env`
has a variable it sets or follows itself: names that start with `REIN_`, `H4RN_` or `XDG_`, `HOME`,
`USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, `CLAUDE_CONFIG_DIR` for Claude Code, `CODEX_HOME` for
Codex, and the variables the agents use for their own sessions. `op://` values are refused too; only
ACP agents read them.

What a pin does not do:

- **It does not check the file.** Keep the program, and every folder above it, writable only by
  administrators.
- **It does not lock the agent's settings.** rein's own arguments come last, and a person's or
  project's configuration still applies. Use the agent's own managed settings for that.
- **`env` is not secret.** rein leaves the values out of its apps, its logs and the error output it
  quotes, except values under 6 characters. The agent and everything it starts can read them, and
  what the agent itself writes in a thread or while signing in is not filtered.
- **Terminal sign-in is separate.** OpenCode and Antigravity sign in from a terminal, where the
  person's own copy runs. Use the pinned path there.

This limits what rein starts. A person with a shell can still run a command themselves, in one of
rein's terminals too.

## Updates

```json
"updates": {
  "mode": "manual",
  "feedUrl": "https://updates.example.com/rein",
  "stableOnly": true
}
```

Set at least one of the three. Each works without the others.

| `mode` | Background check | A person can check and install |
| --- | --- | --- |
| Left out | The person's choice | Yes |
| `auto` | Always on | Yes |
| `manual` | Always off | Yes |
| `off` | Off | No |

No mode installs an update without a person asking.

The mode applies to the desktop app, `reind update` (with `--check`, `--rollback` and `--force`
too), updates another rein asks for, and replacing `reind` while adding the computer over SSH. With
`off`, install new versions with your own software management.

It covers rein itself. Updates of Claude Code, Codex and other agents, the phone app, and the
interface updates a phone downloads are separate.

### Your own feed

**`feedUrl`** is the only place rein's own updates come from. It must be an `https` address with a
host name or a four-part decimal IPv4 address, and no user name, query or fragment. Use at most
one port. Numeric shorthand such as `127.1` is refused.

Serve the files of each [release](https://github.com/chark1es/rein/releases) unchanged, under the
paths GitHub uses:

| Path under `feedUrl` | File |
| --- | --- |
| `latest/download/latest.json` | The newest release's `latest.json` |
| `download/v<version>/SHA256SUMS` and `SHA256SUMS.sig` | That release's signed checksums |
| `download/v<version>/<file>` | That release's other files, under their own names |

Copy a release's files first and `latest.json` last. Its links to GitHub can stay: rein takes only
the file names from them.

rein never falls back to GitHub. When the feed is down, incomplete, or redirects outside `feedUrl`,
the check or the download fails. Every file is still checked against the signing key built into
rein, so the feed cannot serve a build of your own. Whoever can write to the feed still decides
which signed release is offered, so restrict that.

### Stable releases only

**`stableOnly`: `true`** refuses every version that is not plain `X.Y.Z`: nightlies, betas and
release candidates. rein has no nightly channel, and its own feed never offers a pre-release, so
this mainly stops `reind update --version` and `--rollback` to one, and a pre-release in your feed.
It does not remove a pre-release that is already installed; that one updates to the next newer
stable release.

During rollback, rein holds the update lock while it checks the backup, asks it for its version
and restores it. It checks the recorded checksum when available. Older backups without a checksum
can still be used after the file size and platform executable checks.

### What they cover

| Update | `feedUrl` | `stableOnly` |
| --- | --- | --- |
| Desktop app, with the `reind` inside it | Used | Applies |
| `reind update`, `--check` and `--version` | Used | Applies |
| `reind update --rollback` | Not used: it restores the version kept on disk | Applies |
| `reind`'s own check, and updates another rein asks for | Used | Applies |
| `reind` this computer fetches for one it adds over SSH | Used | Applies |
| `reind` another computer copies here over SSH | Refused | Applies |
| `reind` the Windows app installs in WSL | Refused | Applies to the app's own version |

- **SSH:** with a feed, install `reind` on the computer yourself before you add it. An up-to-date
  one is used as it is.
- **WSL:** with a feed, install and update `reind` in the distribution yourself. The app starts one
  that is already there. A policy inside the distribution covers the `reind` there, not what the
  Windows app installs.
- **Not covered:** a first install with rein's install script, a package manager or a container
  image, which don't read the policy.

When the policy cannot be read, `reind` also fetches nothing for other computers, and the Windows
app installs nothing in WSL.

## What it is not

The policy is enforced by the rein installed on the computer. A person who can run their own build
of rein, or who is an administrator, is not held by it. Combine it with your system's software
controls when that matters.
