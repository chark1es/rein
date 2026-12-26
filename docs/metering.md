# Metering and auto-resume

rein keeps a durable usage ledger, provider-limit tracking and automatic
resume after a rate limit (ADR-024). The ledger is local first: every turn is
metered from the harness event stream, stored in SQLite next to the daemon's
other data, and only then synced to rein-connect. Proxy reports are enrichment,
never the source of truth.

## What is measured

| Metric | Definition |
| --- | --- |
| Input tokens | Prompt tokens reported by the harness for the turn, including cached input. |
| Output tokens | Completion tokens for the turn. |
| Cached input (read) | Prompt tokens served from the provider's cache. |
| Cached creation | Prompt tokens written to the provider's cache. |
| TTFT | Turn start to the first `TextDelta`, in milliseconds. |
| Generation time | First token to turn end, minus the union of tool-call intervals. |
| TPS | Output tokens divided by generation time. Tool time never counts. |
| Wall time | Turn start to the turn's `TurnCompleted`. |
| Active | Sum of turn wall time for the queried threads. |
| Idle | Runtime minus active: the gap between the first turn start and the last turn completion. |
| Runtime | First turn start to last turn completion across the queried threads. |
| Cost | See [Cost provenance](#cost-provenance). |
| Turns | Counted ledger rows, after dedupe. |

TTFT and TPS are zero until the first token arrives. A turn that never emits a
token still contributes tokens, cost and wall time but has no TTFT/TPS mean. A
turn that completes while a tool is still running counts the tool time up to
that moment.

The same arithmetic applies before a row exists: `UsageTick` frames are
throttled to about one per second per running turn and carry the live counters,
TTFT, TPS, elapsed and tool time. Ticks are ephemeral and carry no sequence
number; the durable row is written when the turn completes.

A tick's counters are the harness's own plus an estimate for text it streamed
but has not counted yet (four UTF-8 bytes per token); `estimated_tokens` says
how many, and the harness's count replaces the estimate as it arrives,
at the latest with `TurnCompleted`. Its cost is a custom price when one is set,
else the harness's running figure, else the built-in table (ADR-079).

| Harness | Tokens while a turn runs | Context |
| --- | --- | --- |
| Claude Code | Each request, from `message_start`/`message_delta` | Latest request with a prompt count, or `compact_boundary.post_tokens`; window from the result's `modelUsage` (a model's first turn outside the proxy shows tokens only) |
| Codex | Each request, from `thread/tokenUsage/updated` | `last.totalTokens` of `modelContextWindow` |
| OpenCode | Each step, from `session.step.ended` | Latest step; window from OpenCode's model catalogue (`GET /api/model`) |
| ACP agents | `usage_update` counters, when sent | `usage_update.used` of `size` |
| Antigravity | Estimate only; the total arrives with the result | Not reported |

## Context fill

Each thread keeps one context reading (`ThreadMeta.context`, stored with the
row): how much the conversation holds after the latest request that reported
its prompt count (cached input included, plus the reply), or what a compaction
left. A request without a prompt count never replaces it. The summary's
`context_tokens` is that reading, so a finished thread keeps its meter across a
daemon restart; a harness switch clears it.

`context_window` resolves in order: the window the harness reported for this
thread's model; else one the same harness reported for that model on another
thread (learned while running, seeded from stored readings at restore); else
the CLIProxyAPI catalogue's. `context_fill_percent` is the reading over the
window, rounded down. It is never the thread's billed total: every request
re-reads the conversation, so that passes the window within a few turns. Ticks
carry the same two numbers so the meter moves while a turn runs.

## Where the numbers come from

1. **Harness stream (always).** `Usage` events within a turn are merged;
   `TurnCompleted.usage` replaces the accumulated counters when it carries
   accounting. The adapter's own turn report fills gaps when the completion
   event has no usage. This is the self-metered row and it always counts.
2. **CLIProxyAPI performance fork (optional).** When the profile's capabilities
   include `/v8/management/performance`, the daemon polls the last hour every
   60 seconds and stores one `proxy_reported` row per call with a stable
   `proxy_<profile>_<request-id>` row id. Retries of the same call update
   nothing.
3. **Harness cost.** If the turn reports `cost_micros`, that value wins and the
   row's provenance is `harness_reported`.

### Dedupe rule

Self-metered rows always count. A proxy-reported row counts only when it is
**not** already covered by a self-metered row, matched in this order:

1. the same `(thread_id, run_id)`, or
2. the same `correlation_id` (the proxy request id when the fork echoes one),
   or
3. the same `provider` and `model` within ±120 seconds of the self-metered
   turn completion.

Matched proxy rows are stored with `deduped = true` for reconciliation and are
excluded from every report and from the synced total. This is what prevents a
turn from being counted twice when the harness and the proxy both observe it.

## Cost provenance

Each row records a `cost_source`:

- `harness_reported` — the adapter supplied a cost. It wins over any estimate.
- `price_table` — estimated from the built-in price table; `price_table`
  records the table version used.
- `proxy_reported` — supplied by the proxy.
- `unknown` — no price is known. The cost is zero, not free; the UI shows the
  provenance so an unpriced model is visible.

Claude Code's `total_cost_usd` is a running total, not a turn's cost: it covers
every turn the CLI process has run, and from Claude Code 2.1.280 a `--resume`
restores the session's earlier total too. rein records only what the total grew
by since the previous result (t3code #44311). The adapter remembers each
session's last total while the daemon runs, so a session resumed after its idle
process ended still counts only the new turn. When the growth is unknown (the
first turn of a session resumed after a daemon restart, a fork, a rewind, or a total that went down),
the turn reports no cost and is priced from its tokens with the price table, so
spend is never counted twice. Claude Code turns recorded before this fix (rein
2.7.0 and earlier) show more than they cost after the first turn of each
process; those ledger rows are left as they were.

Prices are per million tokens and split plain input, output, cached read and
cached creation. The built-in table (`LIST_PRICES` in
`crates/rein-meter/src/price.rs`) holds the standard-tier list prices from
Anthropic's, OpenAI's and Google's own pricing pages, with the pages and the
date they were read. It matches a model's exact id, ignoring only a snapshot
date, Claude Code's `[1m]` and the effort at the end of a Gemini id. A model
those pages do not price is unknown, never priced like a relative; set a custom
price for it. The estimate does not include fast tiers, long-context rates or
one-hour cache writes, so such turns cost more than it says. A price the pages
announce for a later day is a row in `PRICE_CHANGES`; a turn is priced at what
held on the day it ended (UTC). To refresh the table, read the pages again, then
change the rows, the date and the version.

## Custom prices and hidden models

Both are per-machine settings kept in the meter ledger (`meter_price_overrides`
and `meter_hidden_models`), so every device connected to that daemon (desktop,
web, phone) sees the same ones. `GetUsagePrices` answers with both:
`overrides`, the models the editor can price, and `hidden`.

- **Custom price.** `SetUsagePrices` sets or clears a US$-per-million price per
  exact model id. It replaces both the built-in table and the harness's own
  cost for that model, for past turns too. On the Usage page each "By model"
  row's menu has *Set custom price…* (or *Edit custom price…*), which opens the
  Model prices editor on that model; the header's *Prices* button opens it for
  any model. A row with a custom price says "custom price" beside its name.
- **Hidden model.** `SetHiddenUsageModels` hides (`true`) or shows (`false`)
  exact model ids; a hidden model can be named before it ever runs. Hiding is
  only a view: the model leaves the "By model" table and the chart's per-model
  series and legend, but every total (the stat strip, the harness rows, the
  shares of the remaining rows, the thread usage line) still counts it. A note
  under the table says how many models are hidden and that they are still
  counted, and opens a menu that shows any of them again. The chart's "Total"
  (table column and tooltip) is each bucket's whole total, hidden models
  included; when every model in the chart is hidden it says so instead of
  drawing an empty plot. Until the hidden list is read (or the read fails) a
  view split by model (or any view whose grouping is still being switched)
  stays on placeholders, so a hidden model never flashes in and harness rows
  never get model actions; Refresh reads the list again. Ids match trimmed,
  as the daemon saves them. Hiding from a row offers Undo, bound to the machine it was hidden on:
  switching machines dismisses it, and a change in flight to the machine left
  behind is dropped rather than sent to the new one. The Undo is conditional:
  every hide stamps the models it names with a fresh `mark` (one already
  hidden included) and answers with it, and the Undo sends it back as
  `hidden_by`; the daemon shows nothing, and answers with a conflict, once
  any of those models was shown or hidden again since, by any device. A model
  hidden before marks existed has none, so no Undo can name it. A device that can only
  view prices gets no row actions; the header's *Prices* still opens the
  editor read-only. Only a daemon that reports `hello.usage_hidden_models` keeps
  hidden models; an older one sends no `hidden` and the page offers no hiding.
  Changing either setting needs the `admin` scope.

Hidden models do not touch account limits: a provider's per-model window
(`seven_day:<model>`) is an account fact, not a ledger row, and stays shown.

### Merged models

`meter_model_merges` maps model ids to the name of one "By model" row, so the
same model reached through different routes (`claude-opus-5-5`,
`cliproxy/claude-opus-5-5`, `opencode-go/claude-opus-5-5`) can be counted as
one (ADR-084). `GetUsagePrices` reports them as `merged` (member id → row
name, every member listed, the one named after the row included), and
`SetUsageModelMerges` changes them (`admin` scope; `hello.usage_model_merges`).
Its answer, `UsageModelMerges`, carries the saved settings and, for every model
whose row changed (rules' side effects included), its row before and after,
read under the same lock as the save. A model that ran under a row's name and
is in no other row is listed as a member, even if it first ran after the row
was named.

- **Rules.** The daemon checks a change as a whole, then saves it in one
  transaction: ids and names are trimmed and checked like a price's model id;
  `unknown` (turns with no model) is never merged or used as a name; a row may
  not be named after a model that is in another row; a model that ran under a
  row's name joins that row; a row left with fewer than two models is
  dissolved. Renaming a row sets every member to the new name.
- **Saving.** A merge, hide or price save takes the ledger's write lock when
  it begins (`BEGIN IMMEDIATE`), so a turn recorded on another connection
  between its read and its writes waits rather than failing the save with
  "database is locked".
- **Condition.** `seen_rows` (each row the change was built from, with the
  members the sender saw; empty: no such row) makes a change conditional.
  Under the save lock the daemon refuses with a conflict, saving nothing, if
  any of those rows holds other members now or a named model is in a row not
  listed (checked before any rule), or if the planned change would move a
  model it does not name, other than a row's namesake leaving as its row
  dissolves (a namesake that would join is refused; a change that means it to
  join names it). The Usage page sends it with every change, an Undo
  included. Ids are trimmed with Rust's rule (Unicode White_Space) on both
  sides.
- **Report.** Only a `GetUsage` with `merge_models: true` merges, and only its
  model groups and series. Rows are mapped before anything is summed, so a
  merged row's `tps` and `ttft_ms` are means over every member's turns, and
  the totals are the same as unmerged. The report says which merges it applied
  in `merged`. The Usage page is the only caller that asks; the thread usage
  line, budgets, sync and the rest keep exact ids.
- **Page.** A row's menu has *Merge with…* (pick models, name the row after
  one of them or a name of your own). A merged row shows "· N models" with the
  members in its tooltip; its menu renames, merges more, unmerges, hides every
  member at once, and lists each member with its own custom price and *Remove
  from this row*. Its cost opens the price editor for every model. Merging and
  unmerging, renaming and removing a member offer Undo, bound to the machine
  like a hide. Custom prices stay
  per exact id, and a "custom price" marker shows when any member has one.
  Undo sends the inverse of what the daemon said changed, on condition every
  row it touches still holds what the change left there. When a row changed
  since it was shown, the page reads the rows again and says so ("This row
  changed since it was shown; check it and try again"); a merge or rename
  dialog whose row changes while it is open closes the same way, and a picked
  entry that changes while the dialog is open is unchecked and named. A merge
  into an existing row waits until that row is checked (and stays off while
  the name points at a checked row that changed or went away), and a new
  destination is sent as seen absent. A model on its own named like the row is
  added to the change only if it ran (`UsagePriceModel.ran`, the daemon's own
  rule); one listed only for a price or a hidden setting joins only when
  picked. The reason Merge is off is announced politely and describes the
  button. Merge is offered only when a picked model would end
  up in another row; a rename onto another row's name points at Merge with…
  instead. The price editor trims ids with the daemon's rule too, so a
  member's price lands on its exact id. Rows, the merge dialog and
  every action take their members from the report's `merged`, with ids
  compared trimmed; a report whose merges differ from the prices' makes the
  page read the prices again, and switching machines drops the report so no
  stale row acts on the new machine. Hidden models are matched by exact id; a
  merged row is hidden only when every member is, and hiding it names every
  member it shows (the page's hidden list may be stale, and the row must
  leave), with the row as it was seen (`seen_rows`, as a merge sends it): if
  another device added or took out a member since, the daemon hides nothing
  and the page reads the rows again. The answer to a hide names the models it
  actually hid (`changed`), and its Undo shows only those. An older daemon sends no `merged` and the page offers no
  merging. Account limits are never merged.

## Year in review

The end of Usage → Activity opens a year in review: the year's turns and tokens, its biggest month and
day, the longest run of days with a turn, the harnesses and models used most, and how the work was
split between computers. The code is in `apps/ui/src/features/usage/recap/`.

- **Across computers.** A daemon's `global` report covers only its own ledger, so the app reads every
  connected computer through that computer's own client and adds the answers up. A computer reached
  two ways is read once. The computer picker narrows the review to one of them.
- **Partial years are named.** The review says which computers are offline, failed to answer, are
  still being read, or are on the account but not connected on this device. The picture then says "From
  2 of 3 computers". It is not drawn until every online computer has answered or failed.
- **Days are UTC**, like the report's day buckets, so the year's totals and its days hold the same
  turns. The picker looks back up to ten years across online computers. In January the review opens
  on the year that just ended if there is earlier activity.
- **The line** is one strap with a row per month. Its thickness is the square root of a day's tokens, smoothed
  into the days beside it, so it shows the shape of the year; **View as table** has the numbers.
- **Sharing is local.** The picture is drawn on the device and goes nowhere until the person saves,
  copies or shares it. It holds the totals, the harness used most and the number of computers. The model used
  most and the estimated cost are added only when switched on. Models hidden from Usage on any
  computer are never named, and a computer whose hidden list cannot be read counts as not read.
  A long model name may be shortened in the picture. **Copy text** keeps the full name.
- **Limit.** Two computers that poll the same CLIProxyAPI performance endpoint can each record a call
  made by neither of them ([Dedupe rule](#dedupe-rule) works within one ledger), so such a call counts
  once per computer.

## Limits and resets

While Codex or OpenCode says it is retrying, rein shows the retry and lets the turn continue: a
short 429 that works on the next try never pauses the thread. The same holds for Codex's account
snapshot at 100%, since the request that used the last of the allowance still answers. The reset
either of them named is kept, and used when the turn then fails on a limit (ADR-252). A terminal
error can report a limit through Codex's error code, explicit quota wording or
`429 Too Many Requests`. A number such as `4290` in a diagnostic cannot pause a thread by itself.
For OpenCode, an overloaded service (even one a gateway answers with 429) and an empty balance
(HTTP 402) are ordinary failures, not limits: waiting for a reset fixes neither.

A harness limit becomes a `LimitHit` with the harness, provider/account, model,
`reset_at` (when the provider says), any consumption numbers and the provider's
message. The daemon records it, keeps the thread in Working and sets
`AgentState::Scheduled` when auto-resume is armed. The adapter is the only
judge of whether a failure is a limit: a write that fails before its prompt
reaches the agent carries a typed limit signal when the adapter parsed one, and
the daemon never infers a limit from another harness's error text (an HTTP 413
"payload size limit exceeded", for example, is an ordinary failed turn). A
limit is only recorded while the failed write still owns the turn and its
session, so a shutdown that interrupts the turn while the write is pending
leaves no schedule behind. `GetLimits` returns the history plus the current
policy, and `ListResets` returns schedules and history.

An agent may also answer `end_turn` and only then exit, with the provider's
reset on the exit report. The completion sees a closed transport, waits
briefly for that report, and applies its limit before the turn settles, so the
schedule is armed and the message queued behind the turn stays paused. A real
peer answers with an ordinary newline-terminated frame, so the completion can be
classified before the reader observes the end of stdout; the message queued
behind the turn may then already be promoted. While a dead session's report is
pending, the queue's promotion waits for its verdict instead of starting an
agent, and a turn that was promoted onto the dead transport before that is
handed back to the pause rather than failed: its prompt never reached the
provider, so the armed schedule delivers it after the reset. Only a promoted
turn that produced nothing goes back: a completed tool call counts as proof the
prompt reached the provider's work, so a message the person sent into a dying
session, or a promoted turn that did anything, keeps its own failure instead of
being run again. A limit can also land between a promotion and the prompt's
claim; the pause then saves that prompt on the thread row and a claim that finds
it parked does not write it, so a restart still delivers the person's message
once after the reset. The published `auto_resume` flag comes from the schedule
that was armed, so a limit the ledger or a meterless daemon could not schedule
reads as rate-limited instead of promising a resume with no owner. The
reset a turn already applied is kept on the turn, not only on the live
schedule, so an exit report that repeats it cannot arm a new schedule after the
person cancelled the resume during the wait; a newer reset still arms one. The
same applies when the death is reported only by the exit, with no EOF first: the
live session carries the reset it applied into the dying entry. When several
deaths are waiting for their exit reports, each schedule remembers the
generation that armed it, and an older generation's later, earlier reset keeps
its own row but cannot replace the newer generation's pause. A reset applied by
one generation is never recorded on another, and a requeued write's pause names
the generation that claimed the write. That per-generation rule also covers the
turn's own marker: only the generation that owns the active turn records a reset
on it, so an older generation's delayed exit report cannot make a newer turn's
own completion arm the pause the person already cancelled. When a newer
generation confirms the same reset, the pause keeps its attempt and jitter and
transfers to that generation, so an older generation's delayed report cannot
replace it later.

A session could report a limit and end its turn failed before rein has written
the turn's first prompt to it (the test agent does this; no shipping adapter is
known to). Output read before a prompt is written is normally a finished turn's
late report and is dropped. A session started for this very turn has run no
other, so its usage, its limit and its failed completion are this turn's. Read
between the claim and the write, they wait for the prompt's write to be accepted
and then end the turn, on a person's Send and on a queued message promoted onto
a fresh session alike. Read before the claim, the completion ends the turn
directly and the prompt is not written. Before, a completion read between the
claim and the write was dropped while the limit beside it was applied, and the
thread stayed Working with nothing left to end it.

A death between turns publishes one diagnostic row; it does not raise a failure,
so a thread whose auto-resume just armed stays Scheduled (and a thread with no
limit is not turned into an Error asking for attention by the agent's exit
alone). Each death between turns is tracked by its session generation, so a
message that replaced the dead session and then died itself before the first
exit report arrived still leaves both deaths with their own row and reset. When
several reports describe one death, the exit/status report wins
over the generic stdout-close notice even when its text is shorter; only
reports of the same kind are compared by detail.

### Limits left vs. limits hit

Two different things share the word "limit":

- **Limit hits** (`LimitStatus`, `GetLimits`, `ListResets`): what a turn ran
  into, recorded when it happened, and what auto-resume schedules from.
- **Account limits** (`GetAccountLimits`, ADR-064): a live read of how much is
  left on each account right now — the allowance windows (five-hour, weekly,
  model-scoped, monthly spend, plugin credits), their reset times, a proxy
  credential's cooldown and Codex reset credits. Sources are the local CLIs for
  harnesses that run on their own account (Codex `account/rateLimits/read`,
  Claude Code `get_usage`) and each CLIProxyAPI profile for harnesses routed
  through it (see [cliproxyapi.md](cliproxyapi.md#account-limits)). Nothing is
  stored in the ledger; the daemon caches each source for 60 s, and a `refresh`
  reads again at most every 10 s.

OpenCode Go and Antigravity are read locally too (ADR-065): OpenCode Go with
the Go key OpenCode keeps (database, auth.json or `OPENCODE_API_KEY`) against
`opencode.ai`, Antigravity with the sign-in `agy` saved in its profile against
Cloud Code's quota summary. OpenCode stays in the local source while a proxy
routes it, because its routing keeps the user's own providers. An expired
Antigravity sign-in is an error with `detail_code: sign_in_expired`.

Every account carries a hashed `identity`, and a signed-in daemon shares its own
sources through rein-connect (`PUT`/`GET /v1/account-limits`), so the report
lists each account once across machines and sources, with `machines` and
`also_in` saying where else it was seen and `remote_state` whether other
machines could be included. The daemon reads every source in the background on
this machine's interval (`GetAccountLimitsSettings` / `SetAccountLimitsSettings`;
off, 1, 5 — the default — or 15 minutes), re-reads a source whose failure a
retry could fix after 30 s, backing off (60 s, 120 s, … up to 1 h) while it keeps
failing and never retrying a permanent one (an expired sign-in, a rejected key,
a too-old CLI), and pushes each report as an `AccountLimitsChanged` frame
(ADR-065).

A local read that fails once after a good one (a CLI slow to start, a provider
blip, or Codex and OpenCode Go answering with an error row a retry may fix)
keeps that account's last good bars until the retry 30 s later answers. The row
is dated, and its note says "Couldn't read just now; showing the reading from
…" with why the new read failed. A second failure in a row, a window that has
reset since the good read, a failed read that names another account, or a CLI
that is no longer installed shows the error (or nothing) instead. A failure that
needs you (signed out, too old, a rejected key) shows at once.

Other computers get such a stand-in as an error row that carries the old bars
separately: a computer on this rein or newer shows them, marked stale; an older
one shows the failure, never the old bars as if they were new.

A computer on a newer rein may report a harness, account state or window kind
this one does not know yet. A window of an unknown kind still shows, under its
own label. Any other item this rein cannot read is left out on its own, and
logged as a count only (never a machine name or other value), so every other
computer's limits still show instead of the whole list failing as "an
unreadable reply". A proxy whose newer listing lost a credential that way is
treated as incomplete, so the credential is not taken as removed; an account
whose every window was unreadable says so instead of "No limits reported", and
another computer's readable reading of it is shown first. rein-connect checks a
push the same tolerant way and stores it as sent (only its size caps applied,
and what belongs to other machines cleared), so a computer on the newer rein
still gets every item.

### Scheduling

- **Known reset inside `max_wait`**: resume exactly at the reset plus
  deterministic jitter.
- **Known reset beyond `max_wait`**: retry at the cap and say why, instead of
  abandoning the thread.
- **Unknown reset**: capped exponential backoff
  `min(30 s × 2^attempt, 15 min, max_wait)`; the reason says the provider did
  not report a reset. rein never invents a provider reset it did not observe.
- **A limit that lands after Stop**: recorded, but nothing is scheduled. A
  limit can already be on its way when you press Stop (the agent sat in a
  rate-limit retry, and its last frames still carry the reset). It belongs to the
  work you stopped, so the thread does not restart it at the reset; Resume at
  reset is still yours to press. This holds while the Stop is on its way and
  after the stopped turn ends, until the next turn starts (ADR-228).

Schedules are persisted in SQLite and replayed after a daemon restart. While a
schedule is armed the thread stays in Working, queued input is held, and the
schedule can be cancelled (`CancelResume`) or fired immediately (`ResumeNow`).
Cancelling the pause, or sending a message while a requeued turn is parked
behind it, releases that turn instead of leaving it pending with nothing to
deliver it; a Send's own message queues behind the parked turn. A send that only
finds a stale pause — one that parks no prompt, because an older report armed it
while a replacement turn was already pending — drops it quietly, with no release
and no change of phase. A release never
waits on a storage write: if the ledger or the journal cannot record it, the
error is logged and the prompt is still delivered, because the schedule it was
waiting for is already gone. A released thread is projected as running, not as
rate limited: it leaves the paused phase, drops the limit that explained it and
shows no resume time, without counting a second turn. A pause records the one
dispatch it parks, so a pause armed by an old agent's exit report does not hold a
replacement prompt that a Send has just started. The parked prompt is stored on
the thread row, so a restart restores it and the schedule delivers the person's
message rather than the policy's prompt; a graceful shutdown leaves that parked
turn and its saved prompt untouched for the same reason, and keeps it while the
startup resync is unresolved too — a ledger read that failed does not turn the
prompt into a settled turn that the next boot would replace with the policy's
prompt. A schedule that did not survive the restart releases the prompt
instead, recording the release and dropping the limit exactly as a cancellation
does — but only when a prompt is really parked: a pending turn whose text is
saved on the thread row. An idle thread whose schedule is cancelled, or one
whose cancellation already released its prompt, just loses the stale pause,
with no release event and no change of phase. The restart restores the
schedule ids from the ledger independently of the limit history: a failed limit
read only leaves the reset time unknown for now, and the ticker retries the
resync until every read succeeds — the schedule list, the limit history and the
per-schedule re-check that confirms a restored row — so a restored pause never
stays unnamed and a failed re-check is not left waiting for the next restart. The
retry waits start at a second and double up to a minute, so a ledger that stays
unreadable does not rewrite every thread's summary on every tick; the wait is
measured on a monotonic clock, so moving the system clock backwards cannot
stretch it. A retry never overwrites what changed after it read the ledger: a
newer limit that armed another schedule in that window keeps its own reset and
parked prompt, and only a record whose pause is still unresolved takes the
restored identity. Before a retry binds that identity it re-reads the one
schedule row under the record lock: if the person cancelled it (or it already
fired) after the ledger read, the retry does not bind it and releases the
parked prompt exactly as a cancellation does, instead of leaving the prompt
behind a row that can never fire.

When a schedule fires, the daemon starts a new turn with the policy prompt and
marks the schedule `Fired`. The fire first checks that the thread's record names
the schedule it is about to claim, by its ledger id, so a restarted daemon that
has not yet read the ledger cannot consume a due attempt it does not know
about; the daemon attaches metering and resyncs the record before the ticker
starts for the same reason. If a failed write had put its prompt back for a
retry when the limit armed, that requeued turn is what the schedule delivers,
instead of the policy prompt, so the person's message is not replaced. A newer
limit that replaces the parked pause keeps that prompt named, so a pump-end
advance cannot deliver it into the paused provider. The fire re-checks under
the record lock that the pause on the thread is the schedule it claimed, by its
ledger id: a missing pause, a different pause, or a newer limit that replaced it
while the attempt was being claimed leaves the newer pause alone and starts
nothing (and does not change the model for a failover). A fire only releases the
pending prompt its own pause parks: a turn a Send started is left alone and no
attempt is spent on it. When a claimed fire then finds the record no longer
names its schedule, it records the attempt as `Cancelled` with
`superseded before delivery` instead of leaving the row looking `Fired`; a
newer row that replaced the attempt is never touched. A retried write only
waits for a pause that names its own dispatch, the same predicate the queue
advance uses, so a pause armed by another session generation does not hold a
prompt it does not own. An unknown reset on that requeued-write path waits the
backoff above rather than retrying immediately. A release whose journal append
fails is still projected on the next tick instead of being hidden by a cached
summary.

With `failover = true` and an active proxy profile, it asks the proxy for another
model/account that is not cooling down, records
that choice on the schedule (and emits it in `ScheduleChanged`), and uses the
model for the resumed session. A failed resume moves to `Waiting` with
`last_error` instead of silently losing the thread.

### Failing over now

Instead of waiting for a reset, a limit-hit thread can resume immediately on
another model or account. `ListFailoverOptions { thread_id }` returns the
daemon's default plus every eligible alternative (`rein_proxy::eligible_failovers`,
best first: the head is what `pick_failover` returns); `FailOver { thread_id,
model, account }` fires the schedule now. With no `model` the default is used; a
named model must be one of the options. The choice is recorded on the schedule
and the session restarts on the new model. Without a proxy profile for the
thread's harness there are no options and the reply carries `unavailable` with
the reason; the card's "Fail over…" button is then disabled with it as a tooltip.

## Requests and events

Client requests: `GetUsage`, `GetLimits`, `GetAccountLimits`,
`GetAccountLimitsSettings`, `SetAccountLimitsSettings` (admin), `ListResets`,
`CancelResume`, `ResumeNow`, `ListFailoverOptions`, `FailOver`,
`SetAutoResumePolicy`.

Tool rows carry `ToolCall.stats`: `diff {added, removed}` for edits and
`matches {count, unit}` for searches, derived in `rein_harness::stats` from each
adapter's own result (Claude `structuredPatch`/`Grep` results, Codex `fileChange`
diffs, OpenCode `metadata`, ACP diff content). Tools that report neither get none.

Ephemeral server frames (`ServerFrame::UsageEvent`): `UsageTick`,
`LimitStatus`, `ScheduleChanged`; and `ServerFrame::AccountLimitsChanged`, a
whole merged account-limits report after each background read or refresh. Durable lifecycle changes
(`usage_limit_hit`, `thread_upserted`) stay in the sequenced event log.

`GetUsage` supports thread, workspace, machine and global scopes, grouping by
thread/workspace/machine/harness/model, and optional hour or day buckets.
Ledger rows carry `parent_thread_id` for subagent child threads; a thread-scoped
query with `include_children = true` rolls child turns into the parent's totals,
while the default counts only the parent's own turns.

## Syncing to connect

The daemon pushes unsynced rows in batches of up to 200 every 30 seconds when
signed in. `row_id` is the idempotency key: the connect schema enforces one row
per `(user_id, row_id)` and a retried batch reports duplicates instead of
storing twice. Rows are marked synced only after a successful response.

`POST /v1/usage` ingests a batch; `GET /v1/usage/aggregate` returns the same
report shape as `GetUsage` and excludes `deduped` rows. The connect migration
adds the Phase 5 columns and the unique row index to the existing
`usage_events` table, plus indexes for per-user series and per-workspace
queries. Hour and day buckets come from Postgres `date_trunc`, so global
aggregates use the same definitions as the local ledger.

## Files and configuration

- `rein-meter` — pure turn math, price table, scheduler, ledger, hub.
- `rein-protocol/src/usage.rs` — wire types for reports, limits, schedules and
  sync.
- Daemon `meter.db` (under the data directory) — ledger, limits and schedules;
  separate from `events.db`.
- `Config::meter_db_path()` — override point for the ledger location.

Opening the ledger reads no usage rows. Reports and thread costs read every
column but `raw_json` (the provider's own answer, kept for sync), a subagent's
token budget is a `SUM` in SQLite with the same counting rule as reports, and
`started_at` is indexed for dated reports. A report's query names only the
filters it uses, so a dated report seeks the `started_at` index and a report
for one thread, its subagents or one workspace seeks that column's index,
instead of reading the whole ledger.
