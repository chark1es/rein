# Mobile notifications

Your phone can alert you when an agent finishes, fails, waits for an approval,
asks a question or stops at a limit. Tap the alert to open that thread. Android
and iOS carry the same record and alert on the same transitions. Android can
additionally keep a running turn on screen as an ongoing **Live Update**; an
iPhone shows the same agents in a **Live Activity** and a home-screen widget
that the app keeps up to date while it runs (see [On an iPhone: the widget and
the Live Activity](#on-an-iphone-the-widget-and-the-live-activity)). Their
lock-screen behaviour differs where iOS cannot run app code; the limits below
say exactly where. Delivery goes through
Connect only: a direct or Tailscale pairing is not enough, because the daemon
does not hold a phone's push token and a push provider cannot reach a LAN
address.

## Turning alerts on

1. Sign in to Connect in rein and link the host that runs the agents.
2. On that host, open **Settings → Notifications** and turn on **Send agent
   alerts to my phone through Connect**. This is a machine setting: it is off
   until you turn it on, and turning it off stops the next publish. Turning it
   off works from any client, even one that is not signed in to Connect, because
   the setting belongs to the machine that publishes.
3. In the rein phone app, open **Settings → Notifications → Phone alerts** and
   turn on **Device notifications**. The phone asks for notification permission
   the first time (Android 13 and newer; on iOS the system dialog appears when
   you turn the switch on). The row shows the real state: the OS permission,
   whether this phone registered with Connect (not whether another phone on the
   account did), and whether the Connect server has a push sender for this
   phone's platform. A status call that fails is reported as unknown, not as a
   missing sender.
4. To hear only when an agent needs you, turn off **Finished turns** under it.
   See [Muting finished turns](#muting-finished-turns).
5. On Android you can also turn on **Show running agents as live
   notifications**. It is a separate switch, off by default, for an ongoing
   notification that names a running thread, its project and what the agent is
   doing (Working, Waiting for approval, Asked a question). It still needs
   **Device notifications** on and the phone signed in. See [While an agent is
   running](#while-an-agent-is-running-android-live-updates) below. On an
   iPhone the switch is **Show agents on the Lock Screen**, for the Live
   Activity instead; it needs neither Connect nor Device notifications.

Alerts are quiet only when the app is in the foreground **and** that exact
thread is on screen. Every other thread still alerts, as does the same thread
while the app is in the background. A grouped alert names no single thread, so
it is never quiet for the thread you happen to have open: the other agents in
the group still need you. Tapping a grouped alert opens rein instead of one
thread.

Turning **Device notifications** off removes this phone's registration from
Connect. If that request cannot reach Connect (the phone is offline, or the
relay errors), the app remembers the removal and retries it the next time it is
signed in and opened, so the row does not linger. On Android the phone also
stays silent meanwhile: its notification service ignores data messages while
the switch is off. iOS clears everything already in Notification Centre and
keeps a foreground alert quiet, but for a suspended app that is not a
lock-screen guarantee; see the iOS limits below.

Signing out does two things. The phone's local "signed in and switch on" flag
goes off at once, whatever the relay can be reached for. On Android that is
what keeps the signed-out phone from showing the old account's thread titles on
the lock screen, because its notification service checks the flag before
showing a data message. A pending removal is kept as well and retried the next
time this phone signs in, because the relay row belongs to the account that
signed out. After the credentials are gone the app cannot retry on its own, and
signing out through `POST /v1/auth/logout` also deletes the token-scoped row on
the relay. Turning the switch on again after signing in re-registers the phone.

The phone registers only while the OS allows rein's notifications. FCM and APNs
hand out tokens without that permission, so a phone whose notifications were
turned off in the OS settings would otherwise keep being woken for alerts it
cannot show. When the app finds the permission turned off (at sign-in or on
coming back to the foreground), it removes this phone's registration from
Connect, keeping the switch as you left it, and registers again once the OS
allows notifications (ADR-221). The removal is sent until Connect confirms it
once, so a phone an earlier version registered is removed too.
On iOS the system, not the app, shows a suspended app's alert, so a signed-out
iPhone that cannot reach Connect may still show alerts until the pending
removal succeeds at the next sign-in. That case is listed under iOS limits.

## Muting finished turns

**Finished turns** is on by default and appears once **Device notifications** is
on. Turned off, this phone gets no alert when a turn completes. Approvals,
questions, failures, limits and new sign-ins still alert. The choice is this
phone's own: your other phones keep theirs (ADR-269).

Connect does the filtering, so a muted finish never wakes the phone:

- When finishes and failures land together, the other phones get one **N agents
  finished** alert. A phone that muted finishes gets the failures only.
- A finish still waiting for another attempt when you mute them is dropped. A
  waiting group that holds a failure still goes.
- The choice travels with the phone's registration. If Connect cannot be
  reached, the page says so, and the app sends the choice again the next time
  it opens or comes back to the foreground.

On Android, a muted finish also takes the thread's old notification away: its
Live Update, or a **Needs approval**, question or limit you have dealt with.
Nothing sounds and nothing new appears. A phone that is asleep does this when it
next wakes. If the thread has started another turn by then, that turn's
notification stays, and so does a failure you have not read. This needs the
Android app and a Connect server that both know the message; the app says so
when it registers, and an older app is never sent it. Without both, a finished
agent's Live Update stays until the app next receives that computer's thread
list, usually when you open rein, and the settings page says so. An answered
**Needs approval** then stays in the tray until you dismiss it or the thread
alerts again.

On an iPhone an answered **Needs approval** always stays that way. The Live
Activity is not affected: the app draws it from the thread list, and Connect
never updates it.

A Connect server from before this feature sends every alert. The switch then
shows on, cannot be changed, and says the server has to be updated. An app from
before it keeps getting every alert from a newer server. If a server is updated
after you muted finishes elsewhere, the app tells it within a day.

## What leaves the daemon

Each alert carries exactly this record:

| Field | Example | Notes |
|---|---|---|
| thread id | `th_0192f0…` | Opens the thread on tap |
| thread title | `Fix the flaky login test` | As shown in the sidebar |
| project name | `rein` | Folder name, not the full path |
| state | `working`, `completed`, `failed`, `approval`, `input`, `limit` | `working` is Android's ongoing update; the rest alert |
| transition id | `0192f0a1-…` | Identity of this transition; only used to tell a replay from a new event |
| timestamp | RFC 3339 | When the daemon observed it |

Connect adds one field it already knows to a single alert: `machine_id`, the
rein-connect machine of the daemon that sent the record, taken from that
daemon's own authenticated link (never from the record). The tap uses it to open
the thread on that computer (ADR-221). A grouped alert names no thread, so no
computer either.

There is no field for a prompt, a reply, reasoning, tool output, a diff, a file
path, a terminal byte or a credential. The record is sent over the daemon's
existing relay connection and is separate from the Noise-encrypted session.

A finished turn is classified by its own status, not by the agent state it lands
in. A turn you stopped yourself (`Interrupted`) does not alert. A usage, token or
turn limit that auto-resume will not continue asks you to come back with the
`limit` state; a limit that auto-resume is already handling stays quiet. While a
thread is snoozed, its finished turns do not alert and its turns start no Live
Update; an approval, a question, a failure or a limit still does. A phone that
was told the turn is working or waiting (the thread was snoozed after it started,
or asked for you while snoozed) gets that turn's `completed` as well, because
nothing else would take the entry off its screen. Answering the question or
approval does not put a snoozed thread back to `working`.

The daemon keeps this across a restart: it remembers which threads your phones
show, so the end of a turn it goes on with still reaches them. A turn a restart cut
short that rein does not continue by itself (the thread is snoozed, or its agent
cannot resume) is sent as `failed`, because it waits for you to press
**Continue**; a finish held back until a background task ended is sent as
`completed`.

Connect stores the last transition delivered per (user, thread), keyed by the
transition id. A replay of one frame never alerts twice, while a later
completion or approval that repeats the same state does. Connect also drops a
completion that is more than two minutes old. Transitions that arrive together
are grouped: two or more agents waiting for a person become one **N agents need
attention** alert, and two or more finishing become one **N agents finished**
alert. The count is of threads, not raw transitions, so one agent that raises the
same hand twice inside the group window is still one agent. When a turn start
sends a collecting group early (see below), the next group gets its own full
window: the earlier group's timer never sends it early, so a burst of finishes
that follows is not split into one alert per thread.

## While an agent is running (Android Live Updates)

With **Show running agents as live notifications** on, an Android phone keeps
one ongoing notification for each running thread. It shows the thread title, the
project name and a state word: **Working**, **Waiting for approval** or **Asked
a question**. Tapping it opens the thread. Android 16 promotes it to the status
bar's Live Update surface with an indeterminate progress style when it can: the
app declares the `POST_PROMOTED_NOTIFICATIONS` permission, and the person can
still turn promotion off for rein in the system's notification settings. Without
promotion, and on older releases, the same ongoing notification shows in the
shade.

The switch needs **Device notifications** on and allowed; until then it is
shown but cannot be changed, with a note saying so. Live Updates also need the
phone app at version 1.0.2 or later: Connect never sends the `working` state to
an Android registration from an older (or unversioned) build, because that build
would show "Working" as an ordinary alert on every turn start.

Live Updates first arrive with the 1.1.0 phone app. A phone still on 1.0.1
registers as 1.0.1 and is never sent `working`: the switch is there, but no
running turn appears until the phone app is updated.

The daemon publishes `working` once when a turn starts, never per token, per
tool call or per summary update. The next state for that thread updates the same
notification: an approval or a question changes the state word and still gets
the person's attention, while a turn that starts is silent. Once the last open
approval or question is answered and the turn keeps running, the notification
goes back to **Working**. A finish, failure or
limit replaces the ongoing notification with the normal alert, because both use
the thread's own notification id. When a queued message starts the next turn
straight away, Connect sends the previous turn's finish before the new turn's
`working` frame, so the finish never replaces the running turn's entry. The
reverse holds too: a finish that reaches Connect after a turn start is always
sent after it, so the phone never shows **Working** for a turn that has ended.
Connect sends from a queue per account, so a slow push provider delays only that
account's notifications, never Connect reading the machine's connection, and
one delivery that fails outright does not stop the ones queued behind it.

A turn stopped by the person has no alert, a grouped finish names no thread,
and a phone that muted finished turns may run an app too old to be told to clear
one. Every time the app receives the daemon's thread list, the first one
after a cold start included, it tells the phone which of that machine's threads
are not running, and the phone removes their ongoing notifications. A thread
the list does not name is left alone, since it may be running on another of
your machines. So an entry left by a Stop, a
grouped finish, or a turn that ended while the app was closed goes away as soon as the app is open and
connected to that thread's machine. Opening a thread,
or returning to the app while that thread is on screen, removes its entry too.

The ongoing notification follows the same rules as an alert: none while the
switch is off or the phone is signed out, and none for the thread on screen in
the foreground. With the switch off, a turn start leaves the tray alone unless
the phone still shows a Live Update for that thread from before: the thread's
last Finished, Failed or limit alert stays until you read it. A grouped alert names no thread, so it is never an ongoing
update; each thread's own entry stays until its turn ends. Turning the switch
off, turning **Device notifications** off or signing out removes what is already
showing.

## On an iPhone: the widget and the Live Activity

An iPhone build that includes rein's widget extension (ADR-118) offers two
glance surfaces for the machine the app is connected to:

- **The rein widget** for the home screen (small, medium and large) and the
  Lock Screen. It counts the threads that need you and those working, lists
  the first of them (approvals first, then anything else that needs you, then
  working threads), and opens a thread when you tap it. Add it the usual way:
  touch and hold the home screen, then **+**.
- **A Live Activity** on the Lock Screen and in the Dynamic Island, with the
  same counts and the first thread. Turn it on in **Settings → Notifications →
  Show agents on the Lock Screen**. It is off by default, and it follows iOS
  Settings → rein → Live Activities: when that is off, the row says so and the
  switch cannot be turned on.

Both are drawn from a snapshot the app writes whenever the connected
machine's thread list changes, and every five minutes while it is on screen:
the thread titles, project names and a state word (Needs approval, Needs you,
Working), worded in the app's language. Nothing else is in it: no prompt,
reply or output, as with an alert. The snapshot lives in an App Group that only
the app and its widget can read.

**They update only while the app runs.** iOS keeps an app's code running for a
short while after it leaves the screen, so the widget and the Live Activity are
current while rein is open and for a moment after. Once a snapshot is half an
hour old, both grey out and say **Open rein to refresh**; opening the app
brings them up to date at once. A Live Activity can only be started while the
app is on screen. Updating either from the relay while the app is closed would
need ActivityKit push tokens on Connect and an App Group for the notification
extension; neither is part of this release.

Android keeps its own equivalent, the Live Updates above, which Connect drives
while the app is closed.

## Widgets your agents keep

An agent can keep a small widget for your phone's home screen, such as a release's progress or last
night's test result (ADR-276). It has a title, one large line, a smaller one, a progress bar and up
to five label and value rows.

1. On the computer, turn on **Manage home screen widgets** in **Settings → Sharing & access**.
2. Ask an agent to make a widget. A card shows its whole content; nothing is made until you approve
   it. The thread that made it can change its text later without asking.
3. Open rein on the phone once, then add the widget. On an iPhone, add **rein custom** and choose
   the widget with **Edit Widget**. On Android, choose it from the list that opens when you add
   **rein custom**.

Tapping the widget opens the thread that keeps it. **Settings → Notifications → Phone widgets**
lists every connected computer's widgets, each with **Remove**.

- **Not on a locked phone.** The widget has no Lock Screen size. An iPhone hides its content while
  it is locked, in StandBy and on an iPad's Lock Screen, and shows only the word rein. On Android
  the widget is for the home screen only, and a host on the lock screen gets only the word rein.
- **It changes while rein runs.** The app copies the widgets to the phone when it connects and when
  one changes. Each widget shows when its content last changed. It is not an alert.
- **Where the copy is.** On an iPhone, in the App Group the app shares with its widget. On Android,
  in the app's private files, left out of backups. It travels over the same encrypted connection as
  your threads, never through Connect's alerts.
- **When it goes.** Signing out, or removing or switching off a computer, takes that computer's
  widgets off the phone while the app is open. A computer that is only asleep keeps its widgets; one
  not heard from for 30 days loses them the next time the app starts. A placed widget then says it
  was removed.
- **What it needs.** Android 8 or newer, or an iPhone build with the widget extension (above) on
  iOS 17 or newer.

## How each phone is told

Connect records the platform on each phone's registration row and sends that
phone the shape its OS needs. Both shapes are built from the same record. All of
an account's phones are sent to at the same time (see [Delivery and
retries](#delivery-and-retries)).

**Android** receives an FCM data message under `data`: `rein_alert`,
`state`, `thread_id`, `machine_id` (single alerts from a daemon with a machine),
`project`, `count`, `thread_title` (the raw title, empty
when the thread has none), `at` (single alerts: when it happened, in
microseconds) and, for a grouped alert, `thread_titles` (one title
per line, an empty line for an untitled thread), plus `title` and `body` in
English. The app composes the notification itself, which is what lets a
foreground alert for the thread already on screen never appear in the tray at
all, and lets a running turn become an ongoing Live Update. `working` is sent to
Android phones only; iOS is never sent it.

A phone that muted finished turns, and whose app handles it, gets a **clear** in
place of a finish: `rein_alert` is `clear`, with `thread_id`, `machine_id` and
`at`, and nothing else. The app removes that thread's notification when it shows
an older working, approval, question or limit state than `at`. A clear waits,
expires and is tried again like the finish it stands for (see [Delivery and
retries](#delivery-and-retries)). It is sent at normal priority, so it does not
wake a sleeping phone, and FCM holds it for up to an hour.

The Android app words the alert in the phone's language (English, Simplified
Chinese, Spanish or Japanese, and English for any other) from the state,
project, count and titles: "rein · 已完成", "Requiere aprobación", "エージェント
3 件が対応待ち". The notification channel's name and description follow the
phone's language too; after a language change they are renamed with the next
alert. The English `title`
and `body` are what an app from before this change shows, and what a newer
app shows when a relay from before this change sends no `thread_title`. A
group too large to repeat its titles within FCM's 4096-byte limit is sent
without `thread_titles`; the phone then shows the English list in `body`.
The words live in Android string resources (`push_strings.xml`), described in
[i18n.md](i18n.md#phone-alerts).

**iOS** receives an APNs alert. The `aps` block carries Connect's English
title and body, `sound`, and `mutable-content: 1`. The custom keys are the
fixed record's `rein_alert`, `state`, `thread_id`, `count` and, for a single
alert, `machine_id`, plus the
`project`, `thread_title` and `thread_titles` Android words its alerts from.
The title and body are not repeated as custom data. A grouped alert has an
empty `thread_id`, so a tap opens rein. `apns-expiration` gives the alert the
same 300-second lifetime as the Android message. A single alert also carries an
`apns-collapse-id` made from its computer and thread, so the thread's next alert
replaces it in Notification Centre instead of stacking beside it: a "Needs
approval" that was answered is replaced by that thread's finish. A grouped
alert has none.

`mutable-content` makes iOS hand each alert to the app's Notification Service
Extension before showing it. The extension words the title and body in the
phone's language with the same rules and words as Android ("rein · 已完成",
"Requiere aprobación", "エージェント 3 件が対応待ち") and keeps everything
else. iOS shows Connect's English instead when the app predates the extension,
when the extension fails, or when it has not answered by the time iOS's limit
for it runs out. APNs refuses a payload over 4096 bytes, so when the extra
keys would not fit, Connect drops `thread_titles` first (the phone then words
the group's title and shows the English list of titles), then `thread_title`
and `project` (the phone shows the English alert). The English alert itself is
never dropped for them (ADR-055).

## Delivery and retries

Connect writes each alert to its database, one sealed copy per phone, and then
sends it from there: to every phone on the account at the same time, up to ten
at once. Each phone gets its alerts one at a time and in order, whether new or
tried again, even when several relays share the database, so an older alert can
never land after a newer one. One request to FCM or APNs may take 10 seconds; a
phone whose provider route hangs costs only its own alert, never another
phone's (ADR-219). Just before each send Connect checks again that the phone is
still on the account and not removed, that the computer the alert came from is
still switched on, that a newer state has not replaced the alert, and that the
phone has not muted finished turns since (a finish it muted goes as a clear, if
its app handles one). A relay
only sends to phones on a platform it has credentials for; another relay with
them sends the rest.

What happens when a provider does not take an alert:

- **It asks Connect to wait** (429, a 5xx such as Apple's maintenance 503) or
  **the connection never opened**: the alert waits in Connect's database and is
  tried again after 2 s, 8 s, 30 s, 1 minute and then every 2 minutes, or when
  the provider's `Retry-After` says. It keeps trying for 10 minutes for an
  approval, a question, a limit or a new sign-in, and 2 minutes for an Android
  Live Update. A finish is tried until it is as old as
  `REIN_CONNECT_PUSH_COMPLETION_MAX_AGE_SECS` (2 minutes by default), counted
  from when the agent finished, and never more than 5 minutes. A sign-in
  alert with an approval code is only tried again while that code is still the
  device's and unexpired. Later alerts for the same phone wait behind it. A
  relay restart does not lose it.
- **The request timed out**, or the connection broke after the alert was sent:
  the provider may already have it, and neither FCM nor APNs drops a second
  copy, so it is not sent again. A relay that stopped in the middle of a send
  drops that alert for the same reason.
- **The token is gone** (FCM `UNREGISTERED`, APNs 410): the registration is
  deleted, as it was when the alert was sent. If the phone registered again
  while the answer was on its way, the newer registration stays.
- **The token is refused for this app** (APNs `BadDeviceToken` or
  `DeviceTokenNotForTopic`, FCM `SENDER_ID_MISMATCH`): that counts as a strike.
  A relay pointed at the wrong APNs host or Firebase project gets the same
  answer for a token that works, so one answer deletes nothing. After three
  strikes spread over at least a day, with no alert delivered in between, the
  registration is marked dead: it gets no more alerts, `/v1/push/status` no
  longer reports it as registered, and the next retention sweep deletes it. Any
  alert the provider takes clears the strikes and the dead mark. The app
  registers again at least once a day while it is used, and each registration
  clears them too, so a phone in use is never marked dead by a misconfiguration
  that lasts less than a day. An answer counts only against the registration it
  was sent to: one from before the phone registered again changes nothing.

An alert is stored sealed with the relay's key (`REIN_CONNECT_KEK`), so the
thread title and project name are not readable from the database alone. The
relay holds that key, so it can read them, as it must to hand them to Apple or
Google. A row is deleted as soon as the alert is delivered, given up or
replaced. One whose time is up is deleted the next time a relay looks at the
outbox, which is within 30 seconds while a relay runs, including one with no
push credentials at all; a relay that is down deletes it when it starts again.

Every alert is written for every registered phone that has not muted it,
whichever senders the relay that received it has. A relay sends only the platforms it has credentials for
and leaves the rest to another relay sharing the database, so a relay with only
FCM never marks an iPhone's alert delivered with nothing written.

If writing an alert to the database fails, nothing is sent and the transition
stays undelivered. The computer has usually dropped its copy by then, so the
relay tries the write again, backing off from a quarter of a second to five
seconds, until the alert's time is up; the account's later alerts wait behind
it. A replay of the transition on reconnect is delivered too. If recording a
provider's answer fails, Connect keeps trying to record it while the send is
still its own; after that the alert is treated like a request that never
answered and is not sent again.

A newer state for a thread replaces an older one that has not gone out yet:

- An approval or question answered on another device before its alert left
  (the turn runs again, finishes, or asks something else) is never sent. This
  covers the group window, an account queue that is behind a slow provider, and
  an alert waiting for another attempt, including an iPhone's and one already
  being sent: the newer state is recorded the moment any relay receives it, and
  each alert is checked against it when it is written, sent and put back.
- A grouped request ("2 agents need attention") waiting for another attempt is
  dropped once every thread in it has moved on, and still sent while one waits.
- A finish is replaced only by a later finish. It is never dropped for the next
  turn's start: an iPhone, which gets no Live Update, still gets it, and on
  Android the next turn's update is sent after it. That holds when the next
  turn reaches another relay while the first still collects the finish: the
  finish is marked pending in the database the moment it arrives, the thread's
  later alerts wait for it (for at most a minute, in case that relay stopped),
  and it goes first. A finish and the next turn's start that reach a relay
  while it is still busy with the computer's earlier frames are both kept.
- A waiting Android Live Update is dropped by any newer state of its thread.

## Operator setup: Connect

Push is off per platform until that platform's credentials are configured.
Connect reports each state in `/v1/push/status`; it never pretends to send. A
relay can carry Android, iOS or both.

### Android: Firebase

1. Create a Firebase project and enable the Firebase Cloud Messaging API.
2. Register the Android application id `dev.spwnd.rein` in that project.
3. Create a service account with permission to send FCM messages and download
   its JSON key. Keep it outside the repository and the app bundle.
4. Give it to the relay, either as the JSON itself or as a path to the file:

   ```sh
   REIN_CONNECT_FCM_SERVICE_ACCOUNT=/etc/rein/firebase-service-account.json
   ```

   `REIN_CONNECT_FCM_TOKEN_URL` and `REIN_CONNECT_FCM_URL` default to Google's
   endpoints and exist so tests can point at a mock server.
5. Restart `rein-connect`. The migration creates `push_devices` and
   `push_thread_states`; no manual SQL is needed.

The sender signs an RS256 JWT-bearer assertion with the service account key,
caches the OAuth2 access token until shortly before it expires, and posts a
data message to `https://fcm.googleapis.com/v1/projects/<project>/messages:send`.
A token is deleted only when FCM's error body names `UNREGISTERED` in its
`details[].errorCode`; 429 and 5xx responses, and a token exchange that failed
to reach Google or whose answer could not be read, are tried again from the
outbox ([Delivery and retries](#delivery-and-retries)). A bare
top-level `NOT_FOUND`, or a 404 with no such detail, is not enough evidence: a
wrong `REIN_CONNECT_FCM_URL` or project id also answers 404, and deleting every
token on that would silence the whole account because of an operator typo.
Those answers leave the token in place and only log the failure.

### iOS: APNs

iOS is sent to Apple directly, not through Firebase. The phone app has no
Firebase SDK, so the token it registers is an APNs device token; Connect talks
to APNs itself with the operator's own auth key.

1. In the Apple Developer portal, create an **APNs Auth Key** (`.p8`) for the
   team that owns `dev.spwnd.rein`. Download it once; Apple does not show it
   again. Note its **Key ID** and the **Team ID**.
2. Give all three to the relay, either as the PEM itself or as a path to the
   file:

   ```sh
   REIN_CONNECT_APNS_KEY=/etc/rein/AuthKey_KEYID12345.p8
   REIN_CONNECT_APNS_KEY_ID=KEYID12345
   REIN_CONNECT_APNS_TEAM_ID=TEAM123456
   ```

   When none of the three is set, iOS push is off and the relay starts normally.
   A partial set logs a warning naming all three variables, and a key that
   cannot be parsed logs an error; either way the relay still starts.
   Each iPhone's alerts go out under the bundle id it registered with, which
   must be in `REIN_CONNECT_APNS_TOPICS` (default `dev.spwnd.rein,dev.h4rn.app`);
   a registration that names none (h4rn 1.x phones) uses
   `REIN_CONNECT_APNS_TOPIC` (default `dev.h4rn.app`). A build with its own
   bundle id adds it to `REIN_CONNECT_APNS_TOPICS`. `REIN_CONNECT_APNS_URL`
   defaults to `https://api.push.apple.com`; a development build of the app must use
   `REIN_CONNECT_APNS_URL=https://api.sandbox.push.apple.com` because Apple
   keeps the sandbox and production device sets separate.
3. Restart `rein-connect`. The same `push_devices` migration records each
   phone's platform.

The sender signs an ES256 provider token with the key, caches it for 50 minutes
(Apple's limit is one hour), and posts the alert over HTTP/2 to
`/3/device/<token>`. A token is deleted only on a `410` or an explicit
`Unregistered` reason; `BadDeviceToken` is deliberately not enough, because a
development build pointed at the production host answers with it for a token
that is still valid elsewhere; it only counts as a strike. 429 and 5xx
responses are tried again from the outbox
([Delivery and retries](#delivery-and-retries)), and an expired provider token
is re-signed once. An `.p8` key is a credential:
it belongs only on the relay, never in the app bundle, a CI environment or this
repository.

A device row belongs to the account that registered it. Registration accepts
only the caller's own Connect device id, rotation replaces the old token,
signing out removes that phone's registration, revoking a device deletes its
registration in the same transaction, and account deletion removes all of a
user's rows. A revoked device is never selected as a push target even if a
registration row somehow survives.

## Operator setup: the Android build

`google-services.json` is a build secret and is never committed. Provide it at
build time:

```sh
REIN_ANDROID_GOOGLE_SERVICES_FILE=/absolute/path/google-services.json \
  scripts/mobile-android.sh build
```

The script copies it into the generated, git-ignored `gen/android/app/` tree,
where the Google Services plugin reads it. Without that variable nothing is
copied, the plugin is not applied, and the app still builds: Firebase has no
project to initialise, so Settings reports alerts as unavailable. CI builds
the same way and needs no Firebase credentials.

The Firebase SDK is compiled into every build, so a normal release can enable
alerts without a different native module. The service-account key belongs only
on the relay, never in the APK or an EAS/build environment for the app.

## Operator setup: the iOS build

The iOS app needs no plist and no Firebase project. `apps/mobile/native/ios`
holds a `ReinPush` Swift target, linked from `apps/mobile/src-tauri/build.rs`,
that registers for remote notifications and exposes the same commands as
Android (`push_status`, `push_request_permission`, `push_token`,
`push_set_foreground_thread`, `push_set_enabled`, plus
`push_take_pending_link` for a tap that cold-started the app). Every launch
asks APNs for a fresh token when permission is granted and waits for that
answer; the cached token is only a fallback after a few seconds. That is what
replaces a token Apple retired, for example after a phone was restored from a
backup. The app checks the current token when it signs in and whenever it
returns to the foreground, and puts it on Connect when something changed: the
token, the app version, the device or the account. An unchanged registration is
sent again at most once a day, so a row Connect lost comes back. The token
itself is never stored; only a SHA-256 digest of the registration is (ADR-221).

What the build still needs from the owner is Apple's usual signing material:

1. The `dev.spwnd.rein` bundle id with the **Push Notifications** capability
   enabled, and a provisioning profile that includes the
   `aps-environment` entitlement. `Release` builds use `production`; a debug
   build installed from Xcode uses `development` and must talk to the sandbox
   APNs host above.
2. `tauri ios init` generates the Xcode project and its entitlements file under
   the git-ignored `apps/mobile/src-tauri/gen/apple` tree. The target's
   `.entitlements` file there must also carry `aps-environment`; the generated
   tree is recreated by `ios init`, so add it in your own build setup rather
   than expecting a source change here to survive. Without it, registration
   fails and Settings reports that no APNs token arrived.
3. A device, not the simulator: the simulator cannot receive a remote push
   notification, so Settings on a simulator accepts the switch and then reports
   that no APNs token arrived. This is a limitation of the simulator, not of the
   relay.

CI compiles the simulator build with no Apple credentials at all; it only
verifies the Swift and Rust compile. The `native/ios` package's XCTest target
(`Tests/ReinPushTests`) is checked in but no workflow runs it yet, so treat
those tests as unverified until a macOS job runs an `xcodebuild test` against
a simulator: the package needs UIKit and the Tauri API that `build.rs` stages
during an iOS build, so `swift test` cannot build it. The alert words'
package (`native/ios-notifications`) has no such dependency, and CI runs its
tests with `swift test`.

### The Notification Service Extension

The extension, `ReinNotifications`, is what words an alert in the phone's
language (ADR-055). Its code and words are in
`apps/mobile/native/ios-notifications`; `tauri ios init` does not know about
it, so `scripts/mobile-ios-notifications.sh` adds it to the generated project
after every init. CI and the release workflow run the script; a local build
must too:

```sh
bun run --cwd apps/mobile tauri ios init
scripts/mobile-ios-notifications.sh
bun run --cwd apps/mobile tauri ios build      # or: tauri ios dev / open in Xcode
```

What the owner creates in the Apple Developer account, once:

1. An **App ID** for the extension: `dev.spwnd.rein.notifications` (the app's
   id plus `.notifications`), with no capabilities. The extension does not
   need Push Notifications; the app's own App ID keeps it.
2. A **provisioning profile** for that App ID next to the app's, of the same
   kind (development for a device build from Xcode, App Store for
   TestFlight). With automatic signing (Xcode signed in to the team, or
   `tauri ios build` with an App Store Connect API key) Xcode makes it;
   set `APPLE_DEVELOPMENT_TEAM` when running the script so the extension
   signs with the same team as the app. Tauri's manual signing
   (`IOS_CERTIFICATE` and `IOS_MOBILE_PROVISION`) sets a profile only on the
   app target, so the release workflow does not use it: it installs App Store
   profiles for both App IDs, names them in `ExportOptions.plist` and runs
   this script with `REIN_IOS_SIGNING_STYLE=Manual`
   ([release.md](release.md#ios)).
3. **No App Group** for this extension. It reads nothing the app wrote; it
   only rewords the alert it was handed.

### The widget extension

The widget and the Live Activity (ADR-118) come from a second extension,
`ReinWidgets`, in `apps/mobile/native/ios-widgets`. The same script adds it,
but only when asked, because a signed build of it needs more from the Apple
Developer account than the notification extension does:

```sh
REIN_IOS_WIDGETS=1 scripts/mobile-ios-notifications.sh
```

It adds the `ReinWidgets` target (`<app id>.widgets`, iOS 16.2 and later) and
the App Group `group.<app id>` to the entitlements of both the app and the
extension, keeping what the app's entitlements already held. CI builds the
simulator app with it on. A build without it leaves the extension out, and the
app then reports the widget and the Live Activity as unavailable and offers
neither.

What the owner creates, once, before a release ships it:

1. The **App Group** `group.dev.spwnd.rein`.
2. An **App ID** `dev.spwnd.rein.widgets` with the App Groups capability, in
   that group, and the **App Groups** capability on `dev.spwnd.rein`, in the
   same group. Regenerate the app's profile afterwards so it carries the group.
3. An App Store profile for `dev.spwnd.rein.widgets`, stored base64-encoded in
   the `release` environment as `IOS_WIDGETS_PROFILE`. The release workflow
   adds the extension, installs the profile and names it in
   `ExportOptions.plist` only when that secret is set; until then releases
   ship without the widget, exactly as before.

Nothing here goes in the repository: no profile, certificate, team id or key.

**The extension does not hide alerts.** iOS cannot run app code for an alert
while the app is suspended, except an extension like this one, and an
extension may only drop an alert with Apple's
`com.apple.developer.usernotifications.filtering` entitlement, which Apple
grants on request, plus an App Group to read the app's switch. Neither is
part of this release. The switch-off removal from Connect is therefore the
guarantee while the app is suspended, and it holds only once the removal
reaches Connect: a switched-off or signed-out iPhone that cannot reach the
relay may still show alerts until the pending removal succeeds at the next
sign-in. The in-app delegate enforces the same rule (switch off, exact thread
open, grouped alert) whenever the app is running. Do not rely on the local
flag alone to silence a phone whose removal never reached Connect.

## Limits

- Live Updates are Android only, and Connect never sends the `working` record to
  an iPhone. The iPhone's Live Activity and widget are updated by the app while
  it runs, not by Connect, so they go grey and ask to be refreshed half an hour
  after the app last ran (ADR-118). They also need a build that includes the
  widget extension, and they have been checked by tests and by reading, not
  yet on a device.
- An Android ongoing notification is removed by its final alert, by the app's
  thread list, or by the switch-off/sign-out cancel. If the app is not running
  and the turn ends without an alert (a Stop, or a grouped finish), the entry
  stays until the app is next opened and has fetched the thread list of that
  thread's machine; no frame can remove it sooner. An entry for a thread the
  connected machine does not list (another machine's, or one deleted since) is
  kept, and goes away with that thread's next final alert, with the switch, or
  on sign-out.
- Android needs Google Play services. A device without them cannot receive FCM.
- An alert already on the phone is replaced by the thread's next alert (iOS
  through its collapse id, Android through the thread's notification id), but
  nothing removes it on its own when it is answered elsewhere. On Android with
  Live Updates on, the `working` frame after an answer replaces it; with them
  off, and on an iPhone, an answered "Needs approval" stays until the thread's
  next alert or until the app is opened.
- Transitions still collecting in the one-second group window, or queued behind
  a slow provider, live in the relay's memory: a relay that stops in that time
  loses them. Only an alert a provider did not take waits in the database.
- An iPhone alert is in English when the app predates the Notification
  Service Extension, when the extension fails or runs out of time, or when
  the relay predates the wording fields. The extension's wording and its
  timeout path have been checked by tests and by reading, not yet on a device;
  confirm them on a real iPhone before a release.
- iOS needs a signed build with the push entitlement, installed on a real
  device, and an operator-configured APNs key on the relay. A simulator cannot
  receive a remote push, and a development build must use the sandbox APNs host.
- If the app is force-stopped in Android Settings, delivery stops until it is
  opened again. Android's battery modes can also delay a message.
- Turning the app switch off removes the registration; if Connect cannot be
  reached, the app retries until it confirms the row is gone. On Android the
  phone stays silent meanwhile; on iOS see the next two bullets. Turning off
  the daemon switch stops publishing for every phone at once. Revoking the
  phone from the desktop removes its registration too.
- On iOS, an alert delivered while the app is suspended is shown by the system
  before any rein code runs, apart from the extension, which only rewords it.
  The local switch cannot suppress it; removal from Connect, and the in-app
  delegate, are what keep a switched-off phone quiet. So a signed-out or
  switched-off iPhone that cannot reach Connect may still show alerts while
  suspended, until the
  pending removal succeeds at the next sign-in. There is no lock-screen
  guarantee for that case on iOS; the equivalent guarantee is Android-only.
- On iOS, a tap that launches the app is buffered by the native delegate,
  which is installed during launch as Apple requires, and read once by the app
  during boot, so it opens its thread after a cold start as well as while the
  app is running. This path is compiled in CI but has only been checked by
  reading, not on a device; confirm it on a real iPhone before relying on it.
- A thread moved to Done by hand is a placement, not a finished turn, so it
  does not alert. A turn you stopped yourself does not alert either.
- A turn stopped by a usage, token or turn limit asks for you only when
  auto-resume is off; otherwise the daemon continues by itself.
- Subagent threads are not published separately; their parent thread's
  approvals are.
- Connect keeps no conversation history for push, and the notification text is
  produced from the six fields above, by Connect in English and by the Android
  app and the iOS extension in the phone's language.
