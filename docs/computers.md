# Every computer at once

rein connects to all your computers at the same time and lists their threads in one inbox
(ADR-115). There is nothing to switch.

## What is connected

- **Desktop app:** this computer's own daemon, plus every enabled computer on your rein-connect
  account.
- **Phone and web app:** every enabled computer on your account, plus a computer paired directly
  over your LAN or Tailscale, if you have one.

A computer is left out when its host is switched off under Settings → Hosts (that applies to
every device on the account), when you removed it on this device, or when this device is not
paired with it yet (Settings → Hosts shows how to pair). The desktop never reaches its own daemon
a second time through the relay.

## One inbox

The sidebar, and the phone's inbox, show every connected computer's threads together. While more
than one computer is connected, each row's second line starts with the computer's face and name.
Open any thread and it is there: its computer's connection is already up and its list is already
loaded, so only that thread's messages are read, once. Settle, pin, snooze and wake work on any
row, whichever computer it is on, and so do Regenerate title, Move to project, Turn into project
and side chats. A reply you send goes to its thread's computer even if you open a thread on
another one before it is delivered, and a reply waiting for a computer that is out of reach waits
on that thread, never marked Not sent because another computer is in front. Notifications, the
unread count in the window title and the phone's Inbox badge count every computer.

Dragging threads to reorder them is off while threads from more than one computer are listed. The
row menu's **Move up** / **Move down** still works on the computer in front's threads; another
computer's threads can be pinned, but not moved up or down yet.

## Each computer's state

The hosts menu at the bottom of the sidebar and Settings → Hosts show each computer's own
connection: how it is reached (Direct, Tailscale, Relay), its round trip, and whether it is
online. Choose a computer in the hosts menu to show its projects and start threads there.

**Asleep.** Each computer keeps a record of when it is running. One that is usually off for part
of the day (a laptop that sleeps) says so, and while another of your computers is up it reads
**asleep** instead of offline. Nothing warns about it, and the app never waits for it: if it is
the computer you used last and another one answers first, the app opens on the one that answers.
It takes two days of running for a computer to know which kind it is.

## Removing a computer on this device

Settings → Hosts → **Remove from this device** stops connecting to a computer here and forgets the
threads this device saved from it. It stays on your account and on your other devices. **Add back**
in the same row connects to it again. Signing out forgets the list.

## New threads

A new thread starts on the computer your last new thread started on while it is online, else on
this computer, else on one of your computers that is online. Starting from an open thread keeps
you on that thread's computer. The new-thread chooser has a **Computer** picker at the bottom
while more than one is connected.

## Cost

Computers in the background check their connection once a minute instead of every 10 seconds, so
each one costs a sixth of the idle traffic of the computer in front. Each computer sends this
device the live text of only the threads you have open on it, so one you are not reading sends
just each turn's start and end and its thread list changes, never the words. A quick reconnect to
a computer that has not restarted keeps its thread list instead of reading it again.
