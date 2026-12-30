# Desktop and browser notifications

What rein announces outside the app window, and when it stays quiet. Phone alerts are a separate
path through Connect, described in [mobile-notifications.md](mobile-notifications.md). Which
threads need the person is defined in [ux.md §3](ux.md#3-thread-lifecycle-and-the-attention-model).

| Event | Desktop and browser | Phone ([mobile-notifications.md](mobile-notifications.md)) | In the app |
|---|---|---|---|
| Approval or question | Yes, optional (default on) | Yes, through Connect | Blue dot and the approval card |
| Turn failed | Yes, optional (default on) | Yes, through Connect | Failed state and the blue dot |
| Turn stopped at a usage limit | No | Yes, through Connect | Resume card with the countdown |
| Turn finished | Yes, optional (default on) | Yes, through Connect | Unread dot |
| Host offline | Yes, optional (default off) | No | Connection banner (see [ux.md](ux.md#7-empty-loading-error-and-offline-states)) |

Opening the thread on any device takes a browser's alert about it away; the desktop app cannot
withdraw one it has shown. Every alert deep-links to the thread. Choices are stored per device; phone alerts also need the
machine setting described in [mobile-notifications.md](mobile-notifications.md).

## When a notification fires

On the desktop app and in the browser, a notification stays quiet while the person is already
looking at the thing it names: the window is focused and that thread is open, or the app is focused
for a host going offline. A burst in one thread waits for a quiet period (1 s without another
event, capped at 3 s) and then announces the latest message. Replay is decided by sequence, not by
arrival time: the subscribe answer names the journal head it served, and only events at or below
that boundary are history. A first connect asks from the live edge (`since_seq: null`), so the
daemon sends no history and every frame held during the handshake is news, including one whose
sequence already falls at or below the served head. After a reconnect the client asks for the gap,
and events at or below the answer's boundary are history while later ones are news. A live
approval that arrives while the subscribe is still in flight is therefore news on a first connect
and after a reconnect. A frame that reaches the socket just after the reply is news too: the head
the reply names is kept only as an acknowledged cursor for the next reconnect, never as a reason to
drop a frame this socket has not delivered. If a subscribe outlives its own request
timeout the client keeps holding the buffer until the answer names the boundary (or the socket
closes and the next subscribe replays the range); an older daemon that accepts a live-edge
subscribe with a plain ack, or with no boundary, delivers those frames untagged, since nothing was
replayed.

During a disconnect the app remembers the last state of each thread on that computer. Once
the same journal reconnects, a completion or approval in the gap can alert once. An approval
answered during the gap stays quiet. If the daemon skips a long replay, the first refreshed
list can still show that a known thread finished or started waiting for approval. That list
has no approval text, so the alert just says an approval is needed. If the list reports
an error, the app uses the matching turn’s outcome when it has one. Otherwise the alert
says “The turn ended.” because a stop or a limit looks the same as a failure in the list.
A new active turn clears the previous turn’s alert history. If two consecutive turns
both need approval, the new turn can still alert after a gap. A subagent’s request can
stay open across turns on its parent thread and is announced only once. If the parent
turn ended during the gap and only a new subagent request remains, the app alerts once
for that request even if no new parent turn has started.

The first connection to a computer and a replacement journal start fresh. The first live
list silently replaces saved rows while keeping any newer summaries the app already heard
from the daemon.

A turn counts as finished when the summary's `working` goes from true to false after the
daemon's 2-second grace and no turn is left running. A pinned thread can finish too. During
normal streaming the app also waits for the turn's `turn_completed` event. A routine list
refresh that arrives ahead of that event cannot swallow the alert. A manual placement
(`placed_by_user`) stays quiet. A failure can still alert while the thread is pinned.
A snoozed thread that finishes stays quiet; an approval, a question, a failure or a limit there still
alerts. The phone is quiet too, unless it was told that this turn works or waits for you: then the
finish replaces that (see [mobile-notifications.md](mobile-notifications.md)).
A turn that hands off to a queued turn says
nothing; an interrupted turn reads “Stopped: the turn was interrupted.”, and token and turn limits
say “Stopped”, never “Finished”. A subagent child thread never notifies on its own; the parent's
mirrored approval already covers it, and an approval that arrives before the child summary is
withdrawn once that summary names the child. When several approvals arrive together,
answering one still leaves an alert for an unanswered request the app has yet to announce.
A refreshed list that shows work resumed clears old requests after a gap. Choices are stored per device.

A failure is the turn's own outcome, not a tab's reputation: a live completion that reports a
failure alerts even when the person already placed the running thread by hand, while a manual move
with no new failure stays quiet. One failure is announced once per turn, from the outcome or from
the summary's raised hand, whichever arrives first. A live failure can arrive before any summary
names its thread; the alert waits for that summary, keeping the failed turn's outcome by turn id so
a queued turn that starts in the meantime does not erase it, and is cancelled when the summary
names it a subagent child, whose parent mirrors the moment. A first-connect child failure therefore
stays quiet.

Approvals and finished turns never wait for the host-presence check: a due thread message is shown
as soon as the OS permission allows, and the presence request for a host alert runs beside it. A
queued approval stays cancellable until it is delivered, so an answer that arrives while the
message is still waiting withdraws it. If the shell cannot answer the permission query, nothing
leaves the queue and the same drafts are retried a few seconds later.

Host offline uses the relay's presence for the machines this device is linked to: the live transport
decides the machine it is connected to. That machine comes from the peer, not the account's device
rows: a relay link names the machine pairing recorded from `machine_devices`, and a direct
connection uses the connect machine the daemon reports in `hello` from its own signed-in session.
Only when there is no such id does `hello`'s local host name stand in, and it then matches one
host; a name shared by two machines matches neither, so those hosts are left out of presence and
cannot raise an offline alert for the machine in use. That also means adding a second same-named
machine does not announce the first offline. A verified machine keeps all of its hosts online,
including WSL siblings, because the transport reached the machine rather than one row of it; a
name-only match is narrowed to the host it named, so working in a Windows host or one WSL
distribution does not mark its siblings online. A working connection is never announced as
offline. Before a due alert
is delivered, linked presence is fetched once more: the alert is dropped if the host came back,
the fetch failed or this client disconnected. Whether the relay honours `?linked=true` is
tri-state: unknown until a successful answer arrives, `false` only when that answer lacks the
filter marker. A failed fetch leaves it unknown, so a cached sign-in that is `signed_in` before the
refresh answers does not accuse a current relay; only a relay that answers successfully without the
marker gets the "update the relay" note. Such an older relay returns
every machine on the account without the filter marker the relay adds to a filtered answer;
presence then stands down rather than treating unrelated hosts as this device's links, and
Settings says the relay is too old for the alert. A direct-only session has no independent signal
for other hosts, so Settings hides the Host offline row and says why instead of showing a switch
that cannot fire. The row stays away until the account's first answer arrives, so loading does not
flash “no linked host”. In the browser, an OS permission that is still unknown (`default`) renders
the switches off without forgetting the stored preference; turning one on asks for permission, and
a granted answer applies the stored choices. A denied permission is shown as “Blocked in system
settings” rather than a switch that looks on. The desktop notification plugin always reports
granted, so the desktop app does not claim to know the permission state. A browser `Notification`
constructor that throws (permission revoked, or a context that forbids notifications) is reported
once to the console and the channel then stays quiet for the page instead of throwing on every
message. That failure is one page-level fact shared by the notifier and Settings: Settings says
“Notifications stopped working on this page. Reload rein to try again.” while the OS permission is
still reported as the OS reports it. On Linux the plugin also passes `replaces_id = 0`, so a later
message for the same key stacks instead of replacing; coalescing still limits a burst to one
message per thread. The phone app's own alerts come through Connect instead and are described in
[mobile-notifications.md](mobile-notifications.md).
