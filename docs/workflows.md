# Workflows

A workflow is a multi-step run that the daemon carries out for you: it can run an agent, run a
shell command, ask you a question, run another workflow, sleep, wait for a signal from outside, and
stop early on a condition. Each finished step is saved as soon as it ends, so a restart picks the
run up where it was. Use a
[scheduled task](scheduled-tasks.md) for one prompt on a timer or webhook; use a workflow when the
job has several steps, such as test → write notes → ask → tag.

Workflows are a Labs feature, off by default and set per computer (ADR-152).

## Turn it on

Open **Settings → Labs → Workflows** on the computer that should run them, or press **Turn on
workflows** on the Workflows page. Turning it on needs full access (`admin`) to that computer.
**Settings → Tools → Workflows** then lists the definitions, runs and open questions. On a phone it
is under **Settings → Tools**.

While it is off, nothing starts or moves on: schedules do not fire, webhook paths answer 404, and
the page and `reind workflow list` still show what is in the folder. Runs that were in progress
wait at their next step and carry on when you turn it back on.

## Write a workflow

Definitions are TOML files in the `workflows` folder of the daemon's data directory (the page shows
the full path; on Linux it is usually `~/.local/share/rein/workflows`). The file name without
`.toml` is the workflow's name. Saving a file reloads it at once; a file that does not parse is
listed with the error and its line number instead of being skipped. Dot-files, folders and other
extensions are ignored.

```toml
# ~/.local/share/rein/workflows/release.toml
version = 1
title = "Release"
description = "Run the tests, draft notes, ask before tagging."
concurrency = 1            # runs active at once; later ones queue

[[payload]]                # the start form
name = "tag"
label = "Version tag"
required = true

[[steps]]
id = "tests"
kind = "shell"
project = "~/code/app"
command = "bun run test"
timeout = "20m"

[[steps]]
id = "notes"
kind = "agent"
harness = "claude_code"
project = "~/code/app"
prompt = """
Write release notes for {{payload.tag}}.
The test run said:
{{steps.tests.output}}
"""

[[steps]]
id = "ship"
kind = "ask"
title = "Tag {{payload.tag}} and publish?"
body = "{{steps.notes.output}}"
choices = ["Ship", "Hold"]

[[steps]]
kind = "stop"
if = { value = "{{steps.ship.choice}}", equals = "Hold" }
reason = "Held back {{payload.tag}}"

[[steps]]
id = "tag"
kind = "shell"
project = "~/code/app"
command = 'git tag "$TAG" && git push origin "$TAG"'
env = { TAG = "{{payload.tag}}" }
```

### Steps

| Kind | Does | Keys |
|---|---|---|
| `agent` | Starts a thread and waits for its turn to finish. The agent's final message is the output. | `harness` (`claude_code`, `codex`, `opencode`, `antigravity`, `acp`…), `project`, `prompt`; optional `model` (the harness's default when left out), `mode` (`approval_required` by default, `auto_accept_edits`, `plan`, `full_access`), `agent` (an ACP agent's id), `timeout` (6 h by default, at most 48 h), [`machine`](#run-an-agent-on-another-computer), [`thread`](#continue-a-thread), [`result` and `corrections`](#ask-for-a-result-that-fits-a-schema), [`wait_for` and `quiet`](#wait-for-a-pull-request-or-background-work) |
| `shell` | Runs `command` in `project`. Output is the combined stdout and stderr, the last 256 KiB of it. A non-zero exit fails the run. | `project`, `command`; optional `env`, `stdin`, `shell` (`sh` by default, or `bash`, `pwsh`, `powershell`; PowerShell on Windows), `timeout` (10 min by default, at most 24 h), `continue_on_error` |
| `ask` | Shows a question with 2–6 answers and waits. The answer is the output. | `title`, `choices`; optional `body`, `timeout`, `on_timeout` |
| `stop` | Ends the run as **Stopped**. | optional `reason` |
| `workflow` | Runs another workflow and waits for it. Its result is the output. | `workflow` (its name); optional `payload` (its start form's values), `timeout` |
| `sleep` | Waits. | `duration` (`"90s"`, `"10m"`, `"2h"`, `"3d"`) or `until` (`"2027-01-05T09:00:00+01:00"`) |
| `signal` | Waits for a named signal with typed fields. The fields are the output. | `signal` (its name); optional `fields`, `timeout`, `on_timeout` |

`agent`, `shell` and `workflow` steps can also have a [`retry`](#retry-a-step).

Every step can have an `id` (used to read its output later; `step-1`, `step-2`… when left out) and
an `if`. An `if` compares a rendered value with `equals`, `not_equals`, `contains` or
`not_contains`, after trimming spaces at both ends. When it is false the step is **Skipped**. Pair
it with a `stop` to end a run early. Steps always run in order; there are no loops, and a workflow
cannot run itself, directly or through others.

An agent step's thread is a normal thread: it appears in your inbox, approvals and questions in it
reach you as usual, and **Open thread** on the run jumps to it.

### Run an agent on another computer

```toml
[[steps]]
id = "build"
kind = "agent"
machine = "Studio"             # its name, host id or machine id
harness = "codex"
project = "app"                # a project on Studio: its path, name or id
prompt = "Build the app and report the size."
```

`machine` names one of the other computers on your account, linked as for
[subagents](subagents.md). The thread runs and stays there, under that computer's sign-ins and its
own limit on what other computers may do. `project` must be a project it already has, or `":new"`
for a new folder.

- Approvals and questions are asked on that computer. The run's page here has no **Open thread** for
  the step, and `{{steps.build.thread}}` is empty.
- If the connection drops, the step keeps waiting until its `timeout`. If this daemon restarts, it
  finds the same work again; it is never started twice.
- If that computer restarts while the agent works, the step fails. Give it a [`retry`](#retry-a-step)
  if that should start it over.
- A cancelled or timed-out step keeps its slot until the other computer confirms that the turn has
  ended, so while it is offline the next run waits.
- A computer that is unknown or offline when the step starts fails the step.
- `{{steps.build.output}}` is everything the agent's last turn said, not only its last message.

A name that is this computer's own runs the step here, and `project` must then be a folder path.

### Continue a thread

```toml
[[steps]]
id = "fix"
kind = "agent"
thread = "{{steps.review.thread}}"     # or a thread's id
prompt = "Now fix what you found."
```

The step sends its prompt to a thread that exists and waits for the turn that answers it. The thread
keeps its agent, model and folder, so `harness`, `agent`, `model`, `project` and `machine` do not
apply. `mode` can only lower what the thread may do for this turn; without it the thread's own mode
holds. Subagents and scheduled tasks the turn starts keep to the lower mode too, and it cannot watch
a pull request.

`thread` is a thread id written in the file, or an earlier agent step's thread on this computer. It
cannot come from the payload, so a webhook never chooses which thread is written to. A subagent, a
side chat, a thread working for an outside agent or for another computer, an archived thread, and
one you pressed **Stop** in and have not written to since are refused.

The message says it comes from the workflow. If the thread is busy, it waits in the queue like any
other; removing it there fails the step, and cancelling the run takes it back without touching the
running turn. While the step works, the thread's agent cannot use the tools that control other
threads, as in every thread a workflow starts.

### Ask for a result that fits a schema

```toml
[[steps]]
id = "review"
kind = "agent"
harness = "claude_code"
project = "~/code/app"
prompt = "Review the open changes."
corrections = 2                # optional; 0 to 5

[steps.result]
type = "object"
required = ["verdict", "issues"]
additionalProperties = false

[steps.result.properties.verdict]
enum = ["ship", "hold"]

[steps.result.properties.issues]
type = "array"
items = { type = "string" }
```

`result` is a JSON Schema. The agent is told to end with a JSON object that fits it. When its answer
does not, rein replies in the same thread with what is wrong, up to `corrections` times (2 by
default); then the step fails and keeps the last answer as its output. The corrections share the
step's `timeout`.

The checked object is the step's output, as compact JSON. Read one property as
`{{steps.review.payload.verdict}}`.

The result itself is an object. The keywords are `type`, `properties`, `required`,
`additionalProperties` (true or false), `items`, `enum`, `const`, `minItems`, `maxItems`,
`minLength`, `maxLength`, `minimum`, `maximum`, `title` and `description`. Any other keyword is an
error in the file, so nothing in it goes unchecked.

### Wait for a pull request or background work

```toml
[[steps]]
id = "land"
kind = "agent"
harness = "claude_code"
project = "~/code/app"
prompt = "Open a pull request, watch it, and fix what the checks report."
wait_for = ["pull_request"]    # and/or "background"
quiet = "15m"                  # optional; 10 min by default
timeout = "24h"
```

Normally a step ends with its agent's turn. With `wait_for` it also waits for what the thread itself
waits on, and the turns that starts belong to the step:

- `pull_request`: a pull request the agent watches.
- `background`: subagents, background tasks the agent marked with `background_wait`, and one-time
  wake-ups.

Until the first such turn, the step waits as long as the thread does. After it, the step ends once
`quiet` has passed with nothing new, even if the pull request is still open. When the thread waits on
nothing any more, the step ends within 15 seconds, or `quiet` if that is shorter. The output is the
last of these turns' answer.

- A turn you start in the thread meanwhile is yours, not the step's. The quiet time starts over
  after it.
- When `timeout` runs out while the step only waits, it ends with the answer it has. When it runs
  out during a turn, the turn is stopped and the step fails.
- Cancelling the run stops the turn and ends the watch and the background marks. A subagent or a
  scheduled wake-up keeps running until you stop or delete it.
- After a restart, a watched pull request is still waited for and the quiet time starts over. The
  harness's own background tasks end with the daemon, so nothing is left to wait for there.
- `wait_for` does not work with `machine`, and a correction's turn ends the step without waiting
  again.

### Run another workflow

```toml
[[steps]]
id = "deploy"
kind = "workflow"
workflow = "deploy"                      # deploy.toml in the same folder
payload = { version = "{{payload.tag}}" }
timeout = "2h"                           # optional
retry = { attempts = 2, delay = "5m" }   # optional
```

The child is a run of its own: it has its own page, waits in its own workflow's queue under that
workflow's `concurrency`, and uses the file as it is when the step starts. It is saved together with
the step that waits for it, so a restart never starts it twice.

- `{{steps.deploy.output}}` is the output of the child's last step that finished, or its stop reason
  when a `stop` step ended it.
- A child that fails, or that someone cancels, fails the step. **Retry step** on the parent starts a
  new child. If you retried the child itself instead, the parent's **Retry step** takes that run
  over: it waits for it, or uses its result.
- Cancelling a run cancels every run below it. Cancelling a child only fails the step above it.
- A child that is not done within `timeout`, its time in the queue included, is cancelled and the
  step fails.
- A file whose steps lead back to itself (`a` runs `b`, `b` runs `a`), or that names a workflow that
  is not in the folder, is listed with that error. Runs may nest 8 deep.

### Sleeps and time limits

A `sleep` step and every `timeout` end at a moment saved with the run, so the time the computer was
off or asleep counts. A sleep that ended meanwhile continues as soon as the daemon is back. The
longest wait is 365 days. A sleeping run keeps its slot under `concurrency`.

`ask` and `signal` wait for as long as it takes unless they have a `timeout`. When it runs out the
run fails, or, with `on_timeout = "continue"`, the step is **Skipped** and the run goes on. Check
for that with `{{steps.<id>.status}}`, which is then `skipped`.

### Wait for a signal

```toml
[[steps]]
id = "live"
kind = "signal"
signal = "deploy.finished"
fields = { url = "string", healthy = "boolean", retries = "integer?" }
timeout = "1h"
on_timeout = "continue"
```

A field is `string`, `number`, `integer`, `boolean` or `json` (any value); a `?` at the end lets the
sender leave it out. Without `fields` the signal carries none. Read one as
`{{steps.live.payload.url}}`.

Send it from the command line, a script on the computer, or **Send by hand** on the run's page:

```sh
reind workflow signal wfr_… deploy.finished --set url=https://example.com --set healthy=true
```

- A signal with a missing, unknown or wrongly typed field is refused, and so is a name no step of
  the run waits for.
- One sent before the run reaches its step, or while the run is still queued, is kept for it. Each
  waiting step takes one signal, so a second one with nothing left to read it is refused.
- Give `--id` when a script may send twice: the same id with the same fields changes nothing.

### Retry a step

```toml
retry = { attempts = 4, delay = "30s", backoff = "exponential", max_delay = "10m" }
```

`attempts` counts every run of the step, the first included (2 to 10). `delay` is the pause before
the second one (10 s by default) and doubles each time up to `max_delay` (1 h by default); with
`backoff = "fixed"` it stays the same. The next attempt's time is saved, so a restart keeps it.

- An agent step starts a new thread for each attempt, and a `workflow` step a new child run.
- With `continue_on_error`, a command is accepted as it is only after its last attempt.
- A command the daemon's stop cut short is still **Interrupted**, not retried: rein cannot tell
  whether it finished. Neither is a child run someone cancelled.
- **Retry step** starts counting from one again.

### Tags and subject

```toml
tags = ["release", "app"]
subject = "app@{{payload.tag}}"
```

At the top of the file, `tags` (up to 10) mark every run of the workflow, and `subject` says what a
run is about. It can use `payload`, `run.id` and `workflow.name`. A start can add its own tags and
replace the subject. A child run also carries its parent's tags, and its subject when it has none.

Filter **Recent runs** by typing `#tag` or a subject, or choose a tag on a run. A run must have
every tag given, and exactly that subject. Tags use letters, digits and `- _ . : / @ # +`.

### Templates

`{{…}}` placeholders work in prompts, questions, `if`, stop reasons, `env` values, `stdin`, a
`workflow` step's `payload`, `duration`, `until` and `subject`:

| Placeholder | Value |
|---|---|
| `{{payload.name}}` | A start-form field. A webhook run also has `{{payload.body.path.to.field}}`, `{{payload.headers.name}}` and `{{payload.query.name}}`; a run started by a new issue or pull request has `{{payload.event.title}}` and [more](#new-issues-and-pull-requests). |
| `{{steps.<id>.output}}` | An earlier step's output. Also `.exit_code`, `.choice`, `.thread`, `.status` and `.error`. |
| `{{steps.<id>.payload.field}}` | A field of the signal an earlier `signal` step received, or of an earlier agent step's `result`. |
| `{{run.id}}`, `{{workflow.name}}` | The run's id and the workflow's name. |

A missing value is empty. A placeholder that names a later step, an unknown field or an unknown
root is an error in the file, reported before anything runs.

### Values never become commands

A shell `command` is used exactly as written and can never contain a placeholder; the file is
refused if it does. Put a value in `env` and read it as `"$NAME"` in sh or bash, or `$env:NAME` in
PowerShell, or pass it on `stdin`. The shell reads it as data, so a value such as
`x"; rm -rf ~ #` is only text. Quote it in sh, or it is split into words. `cmd.exe` is not offered
because it expands `%NAME%` before it parses the line. Every shell step also gets `REIN_WORKFLOW`,
`REIN_RUN_ID` and `REIN_STEP`; your own names cannot start with `REIN_`.

A few names change what runs or how a shell or interpreter starts before your command reads
anything: `PATH`, `BASH_ENV`, `ENV`, `IFS`, `HOME`, `LD_*`, `DYLD_*`, `BASH_FUNC_*`, `GIT_*`,
`PYTHONPATH`, `NODE_OPTIONS`, `PERL5OPT`, `RUBYOPT`, `PSModulePath` and the like. You may set them
to a fixed value, but not to a `{{…}}` value; use another name and read it in the command.

## Triggers

A workflow always starts by hand: **Run** on the page (it opens the start form when there are
fields), or `reind workflow run release --set tag=v2.7.0`. It can also start on a schedule, a
webhook, or a [new issue or pull request](#new-issues-and-pull-requests):

```toml
[trigger]
daily = "09:30"              # or: every = "30m" / "6h", or: cron = "0 9 * * 1-5"
timezone = "Europe/Berlin"   # optional; the daemon's zone by default
webhook = true
```

Schedules use the [scheduled-task](scheduled-tasks.md#schedules) engine. A scheduled run uses the
start form's defaults, so a required field needs a `default`. A slot missed by more than ten
minutes, because the computer was off or workflows were off, is skipped rather than run late. A
schedule that can never come round, such as `cron = "0 0 31 2 *"`, is a file error. A slot is saved
together with the run it starts, so a restart never runs it twice. When the queue is full the slot
shows as a **Failed** run that says it did not start; **Retry step** starts it.

`webhook = true` gives the workflow a secret path under `/webhooks/workflows/`. Choose **Webhook**
on its row to see it, copy it or rotate it (admin only), or POST to it through a tunnel, exactly as
for [scheduled-task webhooks](scheduled-tasks.md#webhooks): the same listeners serve it, the body
is capped at 64 KiB, and one workflow accepts 30 deliveries a minute. Credential headers, the
secret path and token-shaped values are removed before the request is saved as the payload. In an
agent prompt each webhook value is wrapped as untrusted data with the same notice webhook prompts
use, and so is what an earlier step printed or reported, since a command can echo the payload. A
delivery that finds the workflow's queue full answers 429. The path and the `webhook = true` line
are checked again once the body has arrived, so a delivery that was still uploading when you
rotated the path or removed the webhook starts nothing.

## Runs

| Status | Means |
|---|---|
| Queued | Waiting for a free slot under `concurrency`. Runs are admitted in the order they were queued, new starts and retries alike; at most 50 wait. Raising `concurrency` admits waiting runs at once. |
| Running | A step is running. |
| Waiting for a signal | A `signal` step is waiting. |
| Needs you | An `ask` step is waiting. It shows at the top of the page and in the run, and raises a desktop or browser notification when **Settings → Notifications → Approvals** is on. |
| Done / Stopped | Every step finished, or a `stop` step ended it. |
| Failed | A step failed or was interrupted. A failed agent step repeats the error its turn ended with, such as an expired sign-in. **Retry step** runs that step again and keeps every earlier result. |
| Cancelled | You cancelled it: a running command and everything it started is ended, and an agent's turn is stopped. Its slot goes to the next run only once the turn has really ended; if the agent's turn will not stop, the run says so and rein keeps trying. A turn paused at a usage limit has its auto-resume cancelled. The runs it started are cancelled with it. |

A run carries out the definition it started with, even if you edit or delete the file meanwhile;
`version` labels which one it was. Each workflow keeps its newest 200 finished runs, and a child run
for as long as its parent is active.

### After a restart

- A run between steps continues with the next step.
- A question or a signal keeps waiting, and a sleep, a `timeout` and the pause before a retry end
  when they would have.
- A `workflow` step waits for the child run it already started.
- An agent step waits for its thread again. A turn the restart cut short continues by itself. Its
  `timeout` still counts from when the step started, including the time the daemon was down, so
  restarts never give a step more time.

### Messages you send to a step's thread

An agent step's thread is an ordinary thread, so you can send it a message. The step waits only for
its own turn, for rein continuing that turn after a restart or a usage limit, and for the turns its
`wait_for` names. A message you send
while the step's turn runs waits in the queue as usual and starts when that turn ends; the step
finishes with its own turn's answer, the next run can start, and your turn is never stopped by the
workflow, even if you cancel the run.
- A shell step that was running is marked **Interrupted** and the run **Failed**, because rein
  cannot tell whether the command finished. It is never run twice on its own; **Retry step** runs
  it again when you know that is safe.

If rein cannot save a step's progress (the disk is full, for example), it tries again a few times.
If that still fails, the run stays as it was saved and continues on the next start, or when you
turn Workflows off and on again; it is not marked failed.

Runs only move while the computer that runs them is on.

## Command line

`reind workflow` talks to the running daemon on this computer, over the same connection as the
[other commands](cli-control.md#how-it-connects). The local access token goes only to a loopback
address, and only after the program there proved it is this computer's daemon. A daemon that is too
old to prove that, or too old for workflows, gets no workflow request and the command says so:

```sh
reind workflow list                       # definitions, with file errors
reind workflow run release --set tag=v2.7.0
reind workflow run release --tag nightly --subject app@v2.7.0 --key build-812
reind workflow runs [--workflow release] [--tag nightly] [--subject app@v2.7.0] [--limit 20]
reind workflow show wfr_…                 # one run with its steps
reind workflow signal wfr_… deploy.finished --set healthy=true
reind workflow retry wfr_…
reind workflow cancel wfr_…
```

`--key` makes a start safe to repeat: the same key and values for the same workflow show the run it
already started, for as long as that run is kept. The same key with other values is refused.
`signal --set` sends a value that reads as JSON (`3`, `true`) as that; use `--json '{"n":"3"}'` for
text that looks like something else.

## From an agent

With **Manage workflows** on in Settings → Sharing & access, a full-access agent can start, list and
read runs, send signals, retry a failed step, withdraw a question and cancel a run
([mcp.md](mcp.md#workflow-tools-labs)). It is off by default and also needs Workflows on in Labs. An
agent cannot answer a question for you. When it withdraws one, the step ends as if its `timeout` had
run out.

The same tools keep small text values for a workflow, such as the last commit it handled, which stay
until they are deleted. Only agents using these tools read and write them so far; a step cannot.

### New issues and pull requests

```toml
[trigger]
on = ["issue_opened", "pull_request_opened"]   # one or both
project = "~/code/app"                         # watch this folder's repository
account = "octocat"                            # only when several accounts fit
```

rein looks at the project's repository about once a minute with the account you added in
**Settings → Source control**. It needs no webhook, tunnel or public address. A folder with several
remotes uses the same one the Issues and Pull requests pages use (`origin`). Bitbucket Cloud has no
issues, so only `pull_request_opened` works there.

- **Only new items start a run.** The first look just notes what is there. An older issue that
  someone edits, comments on or reopens starts nothing. rein sees open items only, so one that is
  opened and closed again between two looks is missed.
- **Each item starts one run**, also across restarts. After the computer was off, rein catches up on
  items opened in the last 24 hours.
- **Turning Workflows off, removing the trigger or changing the repository ends the watch.** It
  begins again with a first look, so nothing opened in between starts a run.
- One look handles at most 10 new items per workflow and event, and goes through at most 250 open
  items. The rest of a burst, and anything that finds the queue full, waits for the next look.
- A look that fails (no account, no access, rate limit) is shown by `reind workflow list` and tried
  again after a growing pause of up to 30 minutes, or when the forge's rate limit allows it.

The run's payload has:

| Placeholder | Value |
|---|---|
| `{{payload.event.kind}}` | `issue_opened` or `pull_request_opened` |
| `{{payload.event.number}}`, `.title`, `.body`, `.author`, `.url`, `.created_at` | The item. A body is cut at 64 KiB. |
| `{{payload.event.labels}}` | Label names, as a JSON list |
| `{{payload.event.repo}}` | `owner/name` |
| `{{payload.event.head_branch}}`, `.base_branch`, `.head_sha`, `.draft` | Pull requests only |

A run without a `subject` of its own gets `owner/name#12`. Payload fields use their defaults, so a
required one needs a `default`.

When an issue started the run, that issue is linked to the thread of every `agent` step, including
those of workflows it runs. You find it on the thread like an issue you linked yourself.

**Anyone who can open an issue chooses its text.** On a public repository that is everyone, and each
new item runs your workflow. The text is treated like a webhook's: token-shaped values are removed,
prompts wrap it as untrusted data, and it can never change a command, folder, harness or `mode`,
which come only from your file. An agent still reads it, so keep `mode = "approval_required"` or
`plan` for such steps, or stop early for people you do not know:

```toml
[[steps]]
kind = "stop"
if = { value = "{{payload.event.author}}", not_equals = "octocat" }
```

## Not yet

- Phone push notifications for questions. The phone shows open questions in the app.
- Editing definitions in the app. Definitions are files you edit on the computer.
- An HTTP path for signals. A webhook starts a run; a signal comes through the command line, the app,
  an agent or a client.

## Protocol

Requests ride one envelope, `Workflow { request }`: `GetSettings`, `SetSettings`, `List`, `Runs`,
`Run`, `Asks`, `Start`, `Answer`, `Signal`, `Cancel`, `Retry`, `WebhookUrl` and `RotateWebhook`.
Reads need `view`; starting, answering, signalling, cancelling and retrying need `approve`; the switch and the webhook path
need `admin`. Changes travel as the transient `WorkflowChanged` event on the `workflows` topic. A
daemon that predates workflows does not set `hello.workflows`, and the app hides the feature there.
Runs and checkpoints live in `workflows.db` in the data directory, separate from the thread journal.
