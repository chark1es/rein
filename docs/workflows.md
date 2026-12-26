# Workflows

A workflow is a multi-step run that the daemon carries out for you: it can run an agent, run a
shell command, ask you a question, and stop early on a condition. Each finished step is saved as
soon as it ends, so a restart picks the run up where it was. Use a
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
| `agent` | Starts a thread and waits for its turn to finish. The agent's final message is the output. | `harness` (`claude_code`, `codex`, `opencode`, `antigravity`, `acp`…), `project`, `prompt`; optional `model` (the harness's default when left out), `mode` (`approval_required` by default, `auto_accept_edits`, `plan`, `full_access`), `agent` (an ACP agent's id), `timeout` (6 h by default) |
| `shell` | Runs `command` in `project`. Output is the combined stdout and stderr, the last 256 KiB of it. A non-zero exit fails the run. | `project`, `command`; optional `env`, `stdin`, `shell` (`sh` by default, or `bash`, `pwsh`, `powershell`; PowerShell on Windows), `timeout` (10 min by default, at most 24 h), `continue_on_error` |
| `ask` | Shows a question with 2–6 answers and waits. The answer is the output. | `title`, `choices`; optional `body` |
| `stop` | Ends the run as **Stopped**. | optional `reason` |

Every step can have an `id` (used to read its output later; `step-1`, `step-2`… when left out) and
an `if`. An `if` compares a rendered value with `equals`, `not_equals`, `contains` or
`not_contains`, after trimming spaces at both ends. When it is false the step is **Skipped**. Pair
it with a `stop` to end a run early. Steps always run in order; there are no loops.

An agent step's thread is a normal thread: it appears in your inbox, approvals and questions in it
reach you as usual, and **Open thread** on the run jumps to it.

### Templates

`{{…}}` placeholders work in prompts, questions, `if`, stop reasons, `env` values and `stdin`:

| Placeholder | Value |
|---|---|
| `{{payload.name}}` | A start-form field. A webhook run also has `{{payload.body.path.to.field}}`, `{{payload.headers.name}}` and `{{payload.query.name}}`. |
| `{{steps.<id>.output}}` | An earlier step's output. Also `.exit_code`, `.choice`, `.thread`, `.status` and `.error`. |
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
fields), or `reind workflow run release --set tag=v2.7.0`. It can also start on a schedule or a
webhook:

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
| Needs you | An `ask` step is waiting. It shows at the top of the page and in the run, and raises a desktop or browser notification when **Settings → Notifications → Approvals** is on. |
| Done / Stopped | Every step finished, or a `stop` step ended it. |
| Failed | A step failed or was interrupted. A failed agent step repeats the error its turn ended with, such as an expired sign-in. **Retry step** runs that step again and keeps every earlier result. |
| Cancelled | You cancelled it: a running command and everything it started is ended, and an agent's turn is stopped. Its slot goes to the next run only once the turn has really ended; if the agent's turn will not stop, the run says so and rein keeps trying. A turn paused at a usage limit has its auto-resume cancelled. |

A run carries out the definition it started with, even if you edit or delete the file meanwhile;
`version` labels which one it was. Each workflow keeps its newest 200 finished runs.

### After a restart

- A run between steps continues with the next step.
- A question keeps waiting.
- An agent step waits for its thread again. A turn the restart cut short continues by itself. Its
  `timeout` still counts from when the step started, including the time the daemon was down, so
  restarts never give a step more time.

### Messages you send to a step's thread

An agent step's thread is an ordinary thread, so you can send it a message. The step waits only for
its own turn, and for rein continuing that turn after a restart or a usage limit. A message you send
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

`reind workflow` talks to the running daemon on this computer. It finds the daemon through the data
folder (`--data-dir`), whatever port it is on, and sends the local access token only after checking that
your own reind listens there, on `127.0.0.1` or `::1`. It says so if none runs, or if the daemon is too
old for workflows:

```sh
reind workflow list                       # definitions, with file errors
reind workflow run release --set tag=v2.7.0
reind workflow runs [--workflow release] [--limit 20]
reind workflow cancel wfr_…
```

## Not yet

- Phone push notifications for questions. The phone shows open questions in the app.
- Starting a workflow from an issue or pull request, signals and shared stores (T3's `signal`,
  `store`), and editing definitions in the app. Definitions are files you edit on the computer.

## Protocol

Requests ride one envelope, `Workflow { request }`: `GetSettings`, `SetSettings`, `List`, `Runs`,
`Run`, `Asks`, `Start`, `Answer`, `Cancel`, `Retry`, `WebhookUrl` and `RotateWebhook`. Reads need
`view`; starting, answering, cancelling and retrying need `approve`; the switch and the webhook path
need `admin`. Changes travel as the transient `WorkflowChanged` event on the `workflows` topic. A
daemon that predates workflows does not set `hello.workflows`, and the app hides the feature there.
Runs and checkpoints live in `workflows.db` in the data directory, separate from the thread journal.
