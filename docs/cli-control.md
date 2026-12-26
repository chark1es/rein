# Drive rein from a terminal

`reind` can do from a terminal what you do most in the app: read and start threads, manage
projects, check usage, change the theme and find out what went wrong. The commands ask the daemon
on the same computer, so it has to be running (`reind serve`, the background service or the
desktop app).

`--json` works on every command here except `reind doctor` and prints the full answer for a script.

## Threads

```sh
reind thread list                          # newest first; --provider, --search, --archived
reind thread show thr_…                    # the last 5 turns; --turns, --before, --tools
reind thread models codex                  # model ids to use below
reind thread start --provider codex --model MODEL "Fix the login test"
reind thread send thr_… "Now run the whole suite"
git diff | reind thread send thr_… -       # a message from standard input
reind thread configure thr_… --model MODEL --effort high
```

- **Start** works in the current folder unless you give `--project PATH`. `--chat` starts without a
  project, and `--worktree` or `--worktree=BRANCH` in a git worktree of its own. The agent asks
  before it runs commands unless you choose another `--mode`.
- **Send** waits behind the running turn. `--steer` gives the message to the agent in that turn.
- **Show** leaves out what tools were given and answered; add `--tools` to see it. When there are
  older turns, the first lines name the command that shows them.
- If the connection drops after a start or a send, the error names an id. Run the same command with
  `--id ID` to find out what happened. It is never done twice.
- If a steered message reaches the agent but rein can't save it, `send` succeeds and warns that the
  message is missing from the transcript. With `--json`, `unrecorded` is `true`. Don't send it again:
  the agent already has it.

### Who receives your text

A prompt goes to the provider and model a thread runs on. `start` has no default for either: you
name both. Moving a thread to another provider sends that provider the conversation so far with the
next message, so `configure --provider` asks first. A script agrees with `--share-history`. The same
goes for another ACP agent, and for an OpenCode model from another vendor (the part before the `/`).

Pi is one agent with several model providers, so a new model there asks too when its provider
changes. rein goes by the model Pi reports it runs and by the list in `reind thread models acp`. It
also asks when those don't settle the provider: a model Pi hasn't listed, a name two providers offer,
or Pi's `default`. A short name that only one provider offers is saved as `provider/model`.
While Pi's model list is loading after a restart, even a change within one provider may need
confirmation. With other ACP agents, rein asks if the part before `/` changes, appears or
disappears. The provider may be unknown when neither name has a prefix.

rein cannot tell when two model ids of the same provider lead to different companies, as they can
behind a proxy.

## Projects

```sh
reind project list
reind project add ~/code/api --name API
reind project rename API "Public API"
reind project remove "Public API"
```

A project can be named by its id, its folder or its name. Removing one keeps its folder and its
threads.

## Usage

```sh
reind usage limits                         # what is left on each account; --refresh
reind usage totals --since 7d --by model   # tokens and estimated cost
reind usage totals --thread thr_…          # one thread and its subagents
```

`limits` shortens email addresses (`s…@example.com`), in JSON too. `--show-accounts` shows them
whole. `totals` covers this computer; `--by` takes `provider`, `model`, `project` or `thread`. Costs
are estimates ([metering.md](metering.md)).

## Theme

```sh
reind theme show
reind theme set graphite --scheme dark
reind theme set --file mine.json --preview # check your own theme first
reind theme clear                          # Quiet, following the device's light or dark
```

Each app keeps its look on its own device, so a rein app has to be connected. The one you used last
is changed; `--app` picks another from `reind theme show`. A theme file has a name and four
`#rrggbb` colours per mode:

```json
{
  "name": "Mine",
  "light": { "bg": "#ffffff", "side": "#eaf0f4", "fg": "#14222e", "accent": "#1f6fd1" },
  "dark": { "bg": "#101418", "side": "#0b0e11", "fg": "#e6edf3", "accent": "#6cb0ff" }
}
```

`clear` keeps your own theme's colours, so `reind theme set custom` brings it back. Custom CSS is
neither shown nor changed ([appearance.md](appearance.md)).

## Troubleshooting

`reind doctor` reports on this computer. `reind triage` turns that into a prompt for an agent:

```sh
reind triage "Threads stop after a minute"             # print it; nothing is sent
reind triage "It hangs" --thread thr_…                 # add that thread's times and counts
reind triage "It hangs" --send --provider codex --model MODEL
```

Without `--send` the prompt is only printed: read it, change it and paste it where you like. With
`--send` rein shows the prompt, asks, and starts a chat with the provider and model you named. There
is no default for either, and a script has to add `--yes`. The agent asks before it runs commands.

If the connection drops after a `--send`, the error names an id. Run the same command with `--id ID`:
if the first try started a chat, you get that chat and nothing is sent again. The prompt is written
anew each time, so the one printed then can differ from the one the chat holds.

The prompt holds versions, counts and whether things work. It leaves out paths, computer names,
addresses, accounts, thread titles, messages and log lines. Your own description goes in as you
wrote it; text shaped like a credential is removed, but read the prompt before you send it.

## Traces

```sh
reind trace thread thr_…                   # turns, tools, time, tokens, failures; --turns
reind trace log                            # warnings and errors by part of rein; --file
journalctl --user -u reind.service -o cat | reind trace log --file -
```

A trace holds counts, times, model and tool names, never a prompt, a command, a path or the text of
a log line. A tool whose name is more than a plain name is counted as `other`. Turns you removed by
editing an earlier prompt are not counted. `trace log` finds the background service's log file where
it writes one; on Linux the service logs to the journal, as in the last line above.

## How it connects

These commands and [`reind workflow`](workflows.md#command-line) work only on the computer the
daemon runs on. They send the local access token (`reind token`) only to its loopback address, never
through a proxy, and never after a redirect. Before that, the program on the port has to prove it
holds the same token, and the token and your text then go down that same connection. The proof is
made for the two addresses of the connection it is given on, so another program that took the port
receives neither, even if it passes the question on to the real daemon.

A connection that ends is not replaced in the middle of a command: the command fails, and the next
connection has to prove itself again. A daemon bound to a wildcard address (`--bind 0.0.0.0:…`) is
contacted through loopback and must provide the same proof. A port forward between the command and
the daemon changes the addresses, so run the command on the computer (or in the WSL distribution or
container) the daemon runs in.

A daemon from before this proof cannot give it. The command then sends neither the token nor your
request and says so; restart the daemon after an update, or update it. This includes
`reind workflow`, which used to work with such a daemon.

Anyone who can run commands as you can use these, as with `reind token`. If your daemon uses its own
`--data-dir` or `--bind`, give the same ones here.
