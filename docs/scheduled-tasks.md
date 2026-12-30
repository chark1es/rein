# Scheduled tasks and webhooks

A scheduled task runs a prompt on the daemon without a client attached. It can
run on a calendar schedule, or whenever an HTTP caller posts to its own secret
URL. The daemon owns the timer, the journal and the webhook path, so closing the
app does not stop a task and a restart does not forget it.

Open **Settings → Scheduled tasks** to create one. For a job with several steps, or one that
waits for your answer in the middle, use a [workflow](workflows.md). The list shows the schedule,
the next real run, the last outcome and whether the task is enabled.

An open editor follows the task: a field you have not touched shows what another device changed it
to, and **Save task** sends only your changes over the task as it is then. A task paused elsewhere
stays paused when you rename it here. When both changed the same thing, the editor names it and
saves nothing; saving again takes your version. A schedule with its time zone and filters counts as
one thing, and so does a harness with its model, effort and fast tier. What you write while a save
is on its way stays in the editor as a change that is not saved yet.

## Schedules

A task runs in one of these ways:

| Schedule | Meaning |
|---|---|
| **Once** | One local date and time, then never again. |
| **Every…** | An interval of minutes or hours, counted from when the task was created. |
| **Daily** | A local wall-clock time every day. |
| **Weekly** | One or more weekdays at a local wall-clock time. |
| **Cron** | A five-field expression: minute, hour, day-of-month, month, day-of-week. |
| **On webhook** | Only when its URL receives a POST. |

Calendar schedules use the task's time zone, which defaults to the daemon's own
(`TZ`, then the system's IANA zone: `/etc/localtime` on Unix, or the Windows
zone mapped to an IANA name). The daemon reports that zone in its handshake, so
the editor's default follows the selected daemon rather than the phone or
laptop you happen to be typing on. The editor offers a searchable list of IANA
names. Intervals are absolute durations, so "every 6 hours" stays six hours
across a daylight-saving change; a daily or weekly time follows the wall clock,
so 09:30 stays 09:30. A time the spring-forward gap skips runs at the first
valid minute after the gap. A **Daily** or **Weekly** time in the repeated
fall-back hour runs at the first occurrence only, so 02:30 in Berlin runs once
on the fall-back day; the same clock time a week later is the next run. A cron
expression with several jobs in that hour returns the earliest UTC instant
among them, so 02:00 and 02:30 jobs in Berlin both run in the first pass. A
**Once** slot is reserved before a run starts. Once its prompt reaches the
thread or queue, neither an edit nor a pause and resume can repeat the same
slot, even in the repeated hour.
Naming a different date, time or time zone in an edit does arm a new slot.
A spent **Once** marker written by a daemon from before the time zone joined
that identity is migrated when the task is opened, so an upgrade cannot arm the
slot again.

Cron accepts `*`, numbers, ranges (`1-5`), steps (`*/15`, `1-30/2`) and comma
lists. Weekdays are 0 (Sunday) through 6, with 7 also accepted as Sunday. When
both day-of-month and day-of-week are restricted, either may match, as in
standard cron. An expression that can never match a real date is refused when
saved.

## Destinations

Each run starts a thread or posts into one:

- **New thread each run** keeps every run separate. The task remembers the
  thread it started last, for the overlap check, but it is not the task's
  permanent thread.
- **One thread, continuing** starts a thread on the first run and posts later
  runs into the same conversation.
- **One thread, fresh session** keeps the same thread readable but clears the
  harness resume ID and any pending rewind or handoff before each run. The
  agent starts without the previous conversation's context.

Changing a one-thread task's workspace or harness starts a new thread on its
next run, because the old conversation belongs to a different checkout or
agent. If someone switches the receiving thread to a different harness or
agent first, the run fails before sending the prompt and the task pauses.
Check the destination before you resume it. Switching to **New thread each
run** drops the task's link to its old thread. The thread remains available. An existing thread takes the task's
model and any specified reasoning effort and fast tier when it accepts the
prompt for an immediate start. A pause or edit that cancels the prompt leaves
your session and its settings alone. A run that waits
behind other work switches it only when its own turn starts, so your turn and
the messages ahead of it run as you sent them. The permission mode
is never raised: the thread keeps the mode the person last gave it, and the run
is capped at the task's saved mode, so it runs with the stricter of the two. A
task saved with Full Access cannot undo a later downgrade to Approval Required,
and narrowing the task narrows its next run.

**Reasoning effort** offers the levels the chosen model reports. Left at **Not
set**, an existing thread keeps its own level and a new one uses the model's
default. **Fast** shows for a model a thread on that computer has already
found to have the tier. A daemon from before these were added ignores them, so
the editor hides both for a computer whose tasks come without them.

When a one-thread task's thread [moves to another computer](thread-move.md),
the next run records one **Failed** entry saying so and pauses the task in the
same write. Create the task on that computer, or edit it to start a new thread.

A thread with an enabled one-thread task keeps its worktree through a clear.
Settings → Worktrees reports it as skipped with **has an enabled scheduled
task**; pausing, deleting or disarming the task releases it.

## Tasks an agent schedules

An agent can schedule work into its own thread with the `schedule_wakeup` and `schedule_task`
tools ([mcp.md](mcp.md#waiting-tools)). Such a task is bound to that thread from the start
(destination **One thread, continuing**) and copies the thread's workspace, harness, model and
permission mode. It names no reasoning effort, so each run uses the thread's own at that time. It is listed here like any other task and can be edited, paused or deleted.

A **wake-up** is an enabled **Once** task that continues a thread it already has. Until it runs,
its thread shows Waiting rather than Done; deleting or pausing it ends the wait. When it comes
due while the thread is still running a turn, its prompt queues behind that turn instead of
skipping the slot, because a once task has no later slot to run in.

## Missed runs and overlap

If the daemon was down at a due time, the task runs once when it starts, not
once for every missed slot. Its next run is then computed from the current
time, so a long outage does not produce a burst.

A slot that comes due while the computer sleeps runs within a minute of it
waking. The timer re-reads the clock at least once a minute rather than
sleeping until the next slot, because on Linux and macOS a sleeping computer's
timers stop, and a daily 09:00 task would otherwise run hours late.

A clock that steps back after a slot was picked (WSL does after the Windows
host sleeps) never runs that slot twice: the next slot is counted from
whichever is later, the slot or the clock.

Each due run starts its thread on its own, so a run stuck while starting (a
slow checkout hook, a harness that does not answer) never holds back another
task's slot. Admission stays one at a time, and at most four runs start at
once; a start still going after two minutes gives its place to the next run and
is left to finish rather than being cut off half way. The slot such a run is
starting is not due again while it starts, and the slots it misses meanwhile
become at most one late run, as after downtime, never one run per slot.
A run takes its place before it is admitted, so when all four places are busy
the next due run waits unadmitted and spends nothing (a once task keeps its
slot). A run admitted but not yet starting starts nothing if its task was
deleted or paused meanwhile, and gives a spent once slot back. When the daemon
stops, a run that is already starting gets two seconds to finish and record
itself. If that takes longer, or the computer loses power, rein checks the
receipt saved with the message. A run already in a thread or its queue gets
its history and next time back without another prompt. A clock run that never
reached either gets its slot back. An outstanding **Run now** or webhook
request still agreed by the task resumes separately. A pause, edit or deletion
before the message arrives cancels the old request. A manual run explicitly
requested on a paused task still runs and leaves the task paused.

If rein cannot read the receipt or find the previous thread, it holds the
task for repair. The task list shows the reason in place of the last run.
Webhooks that arrive during the hold appear as skipped in the run history.
Rein checks again every 30 seconds. A damaged conversation that opened
read-only needs a restart after repair. If a launch is interrupted, rein uses
the same receipt check to resume it or finish its history.
Trimming the list of recent runs keeps the previous thread's identity. An older daemon may have left a spent **Once** slot with no proof
about the message. Rein logs the uncertainty and leaves that slot spent.
Check the thread before using **Run now**.

When two devices edit a task, saving can report that something changed
after the editor's last read. The editor keeps what you wrote, names what is
different, and sends nothing again until you save once more.

A **One thread, continuing** task that comes due while you use its thread
waits: its prompt queues behind the running turn, and the history says
**Started** and that it was queued. At most one run of a task waits. The slots
after it are skipped until it starts, and a **Run now** or a wake-up takes its
place instead of adding a second one, with the task's current prompt. The
waiting prompt is an ordinary row in the thread's queue: you can edit it, send it
now or remove it there, and settling the thread removes it. Pausing or deleting
the task leaves it.

A slot is skipped, and the history says why, when:

- the task's previous run is still working, or a slot is already being started;
- a run of the task already waits in the thread;
- the thread waits for your answer to an approval or a question;
- a usage limit holds the thread: a message sent now would end that pause early.

A task that starts a new thread each run, one that starts a fresh session and a
webhook task never wait behind a turn; they skip. For **One thread,
fresh session** a run still working includes a thread whose turn ended but which still waits
on a background agent, a marked task or a wake-up in its session: the fresh
session would end that work. A watched pull request does not hold the task. Admission is
atomic: it rechecks that the task is still enabled, still due and not already
in flight before any harness is asked to start, so a pause or an edit that
lands first wins. A manual **Run now** on a busy task is refused with a reason
instead of queuing a second prompt, except for a **One thread, continuing** task
whose thread exists: its prompt queues behind the running turn (so an agent can
run its own thread's task from inside a turn), and the schedule is unchanged.
When the thread's queue is paused with your messages waiting (after **Stop**, or
after two failed turns in a row), a **One thread, continuing** run waits behind
them, once however many slots pass, and a **One thread, fresh session** run is
recorded as failed with that reason, because it would drop the conversation your
messages belong to ([composer.md](composer.md#follow-ups-the-queue-and-the-outbox)).
**Run now** on a wake-up spends its one slot, so its clock run does not wake the
thread a second time. **Run now** also works while a task is
paused: the person asked for that run, and it leaves the schedule and the
enabled state alone. Resuming a recurring task computes its next run from now.
It skips slots that passed while it was paused.

If the journal confirms that a **Once** prompt failed before acceptance,
the task gets its original due time back. That includes a wake-up you tried
to run early. The first retry waits at least 30 seconds. If **Run now** creates
the task's first continuing thread during that wait, the scheduled retry still
runs at its deadline and can queue behind the manual run. The wait doubles
after each failure. Restarting rein preserves both the remaining wait and the
failure count. After eight failed starts the task pauses. Saving a
change clears the wait and failure count. You can fix the prompt or model
without moving the original date, even if it has passed. Pausing keeps the
returned slot, even if you paused while the first launch was starting and
the prompt never arrived. If the time has passed when you resume the task,
it can run immediately.

If saving the history fails, rein retries only that write, with the same
backoff. An accepted prompt never runs a second time, and a webhook or manual
run does not acquire a clock time. A slot whose write is still retrying is not
treated as due: the runner wakes on the retry deadline instead of checking the
past slot over and over. If the stored schedule cannot produce the slot after
the current one (an invalid time zone, for example), the run is not
dispatched. The task is disarmed and paused in one write: a **Failed** run
records the reason, and it is committed together with the pause, so the failure
can never be lost while the task stays paused. The pause makes the same decision
from the task's current settings under the same write, on the first attempt and
on its retry; if that write fails, the pause is staged with it and retried. A
person who fixes the schedule meanwhile keeps the task
enabled, still gets the original failure in the history, and the slot runs once.
No thread is started for a run that could never be recorded and
no backoff starts another; the toggle reads **Resume** instead of offering to
pause a task that will never run, and the thread's checkout stops being held
for worktree cleanup. On opening a stored task, the pause is restored only when
its newest clock-scheduled run is that disarm failure and it has no next slot —
a **Run now** pressed after the disarm does not hide it; a row with an
unreadable timestamp and no such failure is left exactly as stored, so its
checkout stays protected. Fix the schedule and resume the task to run it again. A
**Once** task whose run started is spent even when its write is still
retrying.

The history keeps the newest 100 runs per task, and a run and the task's
advanced clock are committed in one journal transaction. Each entry records the time, the
slot it was due for, the thread it used, the outcome (**Started**, **Skipped** or
**Failed**) and the failure or skip reason. A thread a run started is one click
away under **History**.

## Webhooks

Choose **On webhook** as the schedule. Saving gives the task a random 256-bit
path under `/webhooks/`, which **anyone holding it** can use to start a run. The
path is a secret: a listed task and a change event carry only a "has a URL"
flag, and the editor reads the path through an admin-only request when its panel
opens. The editor's **Copy** and **Rotate** controls work on that value; when the
reveal is denied or fails, the editor says why instead of leaving a silent
"Hidden". Rotating replaces
the path immediately and the old one answers 404. Every request is a POST;
other methods receive 405. The path is checked and a delivery slot taken before
the body is read, parsed or copied, so a wrong path is cheap. The body is capped
at 64 KiB (413 when larger) and one task accepts 30 deliveries in a rolling
minute (429 after that). An accepted request answers 202 immediately and starts
the run on its own task, so a slow harness never delays the caller. Two
deliveries that arrive while one is starting start one run; the other is
recorded as a skip. A skip during recovery names that reason in the response.
If rein cannot save the launch, it returns HTTP 503 so the sender can retry.
Once rein has read the complete request, it continues processing the delivery
even if the sender disconnects. Check the run history before sending it again.

### Filters

A sender often posts more than you want: a GitHub `pull_request` hook also fires
for labels, edits and every push. **Filters** say which deliveries start a run.
Each names one value, a test and, except for **exists**, a text:

| Value | Test | Text |
|---|---|---|
| `headers.x-github-event` | is | `pull_request` |
| `body.action` | is | `opened` |

A value is named like a placeholder below, without the braces: `body.` and a dotted
path, `headers.` and a name in any case, or `query.` and a name.

| Test | Matches when |
|---|---|
| **is** | the value is exactly this text |
| **is not** | the value is there and is another text |
| **contains** | the text has this text somewhere in it, or the list has it as an entry |
| **exists** | the value is there |

Every filter must match. A value the delivery does not have, or that is `null`,
matches none of the tests, **is not** included. Numbers and `true` or `false`
compare as they are written in JSON, upper and lower case differ, and an object
matches only **exists**. The text is not a pattern. A task has at most 16
filters, with a path of up to 200 characters and a text of up to 500. A header
that carries a credential cannot be tested, because rein removes its value first.

A delivery that does not match is answered 202 with `"status": "ignored"`, so the
sender does not repeat it. It starts nothing, does not hold up a matching one that
arrives at the same time, does not count toward the 30 a minute, and leaves no
entry in the history. The list shows how many were ignored since the daemon
started or the filters changed, and which value the last one failed on; reload it
to see new ones. The daemon reads at most 300 deliveries a minute for a task with
filters (429 after that).

If you edit the task while a delivery is arriving, the filters as you saved them decide.

Filters are not a password: anyone with the URL can send a body that matches. A
computer whose daemon is older than filters does not offer them. If you go back to
such a daemon, it ignores saved filters and runs the task for every delivery.

### Placeholders

The prompt decides what the agent sees. These placeholders are filled from the
request:

| Placeholder | Value |
|---|---|
| `{{body.path}}` | A JSON field by dotted path, such as `{{body.pull_request.html_url}}`; array indexes work too. |
| `{{headers.name}}` | A header, case-insensitively. |
| `{{query.name}}` | A query-string value. |
| `{{body}}` | The raw body. |
| `{{request}}` | The method, path, query, headers and body, with the secret path segment and credentials removed. |

A missing value becomes empty. At most 64 placeholders may appear in one
prompt, and a rendered prompt is capped at 512 KiB. Each value is wrapped in a
`<webhook-data name="…">` element, and the prompt opens with a sentence saying
that text is untrusted request data. The secret path segment is replaced with
`[redacted]`, credential headers (`Authorization`, `Cookie`, `X-…-Token`,
`X-Hub-Signature…`) lose their values, and the forge token patterns are removed
from the body, query and header values, so a delivery cannot echo a credential
into the transcript. A value cannot close its own element: `&` and `<` are
escaped, so an entity-encoded closing tag is inert too. This helps an agent tell a
delivery from the person's instructions; it does not make the body safe. Anyone
with the URL can start a run with any content.

### Who can reach a webhook

Which listener answers a webhook is explicit:

| Listener | Webhooks? | Who can reach it |
|---|---|---|
| The primary bind (`--bind`, default `127.0.0.1`) | Yes | This machine only while the default is loopback; a non-loopback `--bind` serves webhooks on that address instead. |
| An extra bind you name (`--extra-bind`) | Yes | Whatever that address exposes. |
| The tailnet address Tailscale auto mode discovers | No | Paired devices for `/secure`; plain HTTP webhooks are absent. |
| The Settings → Network access LAN listener | No | Paired devices for the Noise routes only. |
| The Connect relay | No | It carries the typed WebSocket, not plain HTTP. |

Exposure follows the address you configured: the default loopback bind is
reachable only from this machine, while a `--bind` on a LAN or tunnel address
serves its webhook paths to whoever can reach that address. A public URL
therefore needs a tunnel in front of the bind port, such as Tailscale Funnel,
Cloudflare Tunnel, ngrok or a reverse proxy, unless the bind itself already
names a reachable address. An explicit extra bind is the way to serve webhooks
on a LAN address without a tunnel. The editor shows the path and not a host because the daemon cannot know
which public name you use.

## Protocol

The requests are `ListSchedules`, `CreateSchedule`, `UpdateSchedule`,
`DeleteSchedule`, `SetScheduleEnabled`, `RunScheduleNow`, `ListScheduleRuns`,
`RotateScheduleWebhook` and `GetScheduleWebhookUrl`. Reads need the `view`
scope; every write and the reveal need `admin`, because a task can start work
and a webhook path is a secret. A listed task never carries the path, and
`ScheduleEvent` never does either: `RotateScheduleWebhook` and
`GetScheduleWebhookUrl` answer with a `ScheduleWebhookUrl` body instead. `ScheduleEvent` is a transient frame that carries the current task after
a create, edit, run, enable/disable or rotation; a reconnecting client re-reads
the list instead of replaying it. A draft without `webhook_filters` keeps an edited
task's filters, so an older client cannot drop them unsaid, and an empty list clears
them. `hello.schedule_filters` says that the daemon keeps filters at all. Tasks, secrets and history live in the daemon
journal (`daemon_schedules`, `daemon_schedule_runs`), so they survive a restart.

A webhook task cannot be run with **Run now**; call its URL instead.
