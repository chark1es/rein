# rein privacy policy

Effective: 5 December 2026

rein is built and run by one independent developer (the owner of the
`chark1es/rein` project on GitHub). This page explains what the rein apps and
the hosted rein service handle, and why. It covers the phone app
(`dev.spwnd.rein`), the desktop app, the `reind` daemon, the rein website, and the
hosted relay at https://rein.spwnd.dev with sign-in through https://orbit.spwnd.dev.

## What rein is

rein lets you run and watch coding agents on your own computer and follow them
from your phone. The agents, your projects, your prompts and their replies live
on your computer, in the rein daemon. The phone app is a remote view of that
daemon.

Your phone can reach your computer directly (on your local network or a
Tailscale network), or through the hosted relay. You only need a rein account
to use the relay, phone alerts, and syncing between machines. Pairing over your
own network works without one.

## What we collect and why

If you only pair your phone with your computer over your own network, we
collect nothing: the phone and the computer talk to each other directly.

If you sign in to the rein service, the relay keeps the following:

- **Your account.** From the sign-in service we receive and store your email
  address, whether it is verified, your display name, a profile picture link if
  your sign-in profile has one, and an account identifier. We use these to
  recognise you and to show you which account you are signed in to.
- **Your devices and computers.** Each phone, desktop or daemon you sign in
  gets a record with its name (your computer's hostname by default, which you
  can rename), its type and platform (for example "android" or "macos"), public
  keys that prove it is yours, and when it was last seen. For each computer we
  also keep the list of its hosts (such as WSL distributions) and the network
  addresses your phone can try to reach it on (for example its local network or
  Tailscale address). We use this to connect your phone to the right computer.
- **Pairings and device links.** When you pair a device, we keep a record of
  the pairing, which devices it links, what it is allowed to do, and a hashed
  copy of the one-time pairing code. We never keep the code itself. Devices
  signed in to the same account are also linked to that account's computers
  automatically, so your phone can reach your computer without a code; we keep
  a record of each such link and remove it when the device signs out, its
  sign-in expires or it is removed.
- **Sign-in sessions.** For each signed-in device we keep its session records.
  When a device renews its session we record the IP address the request came
  from and its user agent. We use these to keep your account secure and to spot
  misuse. We also keep a security log of account events, such as sign-ins,
  sign-outs, device renames and revocations, and remote actions your devices
  take on your computers (for example "a thread was created"). The log holds
  identifiers and counts, not your prompts, files or terminal output.
- **Phone alerts (only if you turn them on).** If you turn on Device
  notifications on your phone and turn on alerts on your computer, we store your
  phone's push token, its platform, the app's package name and version, and
  whether you muted alerts for finished turns and can have old ones removed. When an
  agent finishes, fails, needs approval, asks a question, or (on Android)
  starts working, your computer sends us a short record: the thread's title, the
  project's folder name, the state, and an id. We pass the title, project name
  and state to Apple or Google to show the alert, with the thread's id and your
  computer's rein id so a tap opens it on the right computer. Google also gets the
  time it happened. For a finished turn you muted, Google gets only those two ids and
  the time, so an Android phone can remove the thread's old notification. We keep only the
  thread id and its latest state, so the same event never alerts twice. When
  a new device signs in to your account, we alert your other phones with its
  name, kind and, if you require approval, its approval code. Each alert is
  written to our database, encrypted with a key the server holds, just before
  it is sent, and deleted once Apple or Google takes it. If they cannot take it
  right away, we keep trying for up to 10 minutes (a finished agent for up to
  2 minutes after it finished). An alert whose time is up is deleted the next
  time the server checks, normally within 30 seconds; if the server was down,
  when it starts again.
- **Usage and cost reports.** When your computer is signed in, it uploads a
  record of each agent turn: the thread and run ids, the project folder path,
  the agent tool and model used, the provider, token counts, estimated cost and
  timings. We use these to show your usage across all your computers.
- **Account limits.** If you use the limits view, your computers upload a
  snapshot of your AI provider allowances (account labels, hashed account ids
  and usage windows, never keys or tokens) so your other computers can show them.
- **Skills you sync.** If you sync skills between computers, we store each
  skill's name, description and version, and its contents encrypted at rest.
  Your computer scans skills for secrets and refuses to upload any it finds.
- **MCP servers you sync.** If you sync MCP servers between computers, we store
  each server's name and settings (command, address, the names of its variables
  and headers, which tools it is on for) encrypted at rest. Its secret values,
  such as tokens, are encrypted by your computer to each of your other
  computers that you confirmed, before they leave it; we store that ciphertext
  (with the public keys of the computers it was encrypted by and for), and the
  note each computer sends to a computer you confirmed on it ("I confirmed
  you", which only makes that computer ask you), but have no key to read or
  forge either. We can see which of
  your computers sent such a note to which, and when, and which of your
  computers each one takes encrypted values from, but not what a note says.
  Removing a computer deletes what was encrypted for it or by it.
- **Sign-in tokens.** We keep the refresh token from the sign-in service,
  encrypted at rest, so we can sign you out of it when you sign out of rein.

Every server also briefly holds the IP address of each connection in memory,
to rate-limit abuse.

### Voice and dictation

If you use browser dictation, your browser decides where it processes
audio. Host dictation sends the recording to the computer running the
thread. It uses the local model you select or sends the audio to the
transcription service you configure. Downloading a local model contacts
Hugging Face for the model files, PyPI for the speech software and GitHub
Releases for the voice detector (Silero VAD). Each service can see the
download request and the computer's IP address.

Optional cleanup sends the transcript to the text model you choose.
Choosing a local speech model does not also make cleanup local. Read aloud
uses the voices your browser or operating system provides. Some voices
process the text online.

### Pull request guides

When you ask for a review guide, rein sends the pull request title, branch
names, description, file names and excerpts of the changes to the model
shown on the page. This can include private code. The guide and your reading
position are saved on that device. Opening a pull request does not request
a guide.

### A browser on your computer (only if you turn it on)

Your computer can run a browser for you and your agents. The sites it opens
see it as they see any browser, from your computer's address. A profile you
make keeps the cookies and storage of the sites you sign in to in a folder on
that computer. rein does not read those files, does not copy them to our
servers or your other devices, and does not import them from another browser.
Pictures of a tab go to the device you watch it on, over the same connection
as your threads. An agent's recording is kept on your computer like a file
attached to the thread. Deleting a profile deletes its folder.

### Memory (only if you turn it on)

Memory is a Labs feature on your computer, off until you turn it on. It keeps
short notes about you, your projects and what worked, written by you or saved
by your agents, in a file on your computer (`memory.db`). Unless you turn on
sync (below), none of it is sent to the rein server. When an agent runs a turn,
the notes that fit that turn are added to what your computer sends that agent's
model provider (for example Anthropic or OpenAI), the same way your prompt is:
they reach that provider under its own terms. rein refuses to save notes that
look like keys, tokens or passwords. You can export every note, turn memory off
for a thread or a project, and delete one note or all of them in Settings →
Memory; deleting a note does not touch your conversations.

A note reaches the model provider of every thread that received it. Threads
that already received a note keep it in their history until they compact or
start fresh, so deleting or unpinning a note offers to start those threads
fresh.

### Syncing memory and instructions (only if you turn it on)

"Sync memory and instructions" is a Labs switch for your account, off until you
turn it on. With it on, your memory notes, the projects they belong to and your
custom instructions travel between the computers you trust, so each has the
same copy. They reach the rein server only as ciphertext, sealed with a key the
server never holds: your computers make that key and pass it only to computers
you confirmed by comparing a key fingerprint on both screens. The server stores
the sealed records so a computer that was off can catch up, and it can see how
many records there are, roughly how large each is, when they change and which
of your computers wrote them, but not what they say, which project they belong
to or which repository it is. Phones and the web app never hold the key.

Some things never sync: notes you keep on one computer, notes and instructions
for folders that are not repositories, retrieval indexes, and usage counts. A
note or instruction that looks like a key, token or password is never sealed;
Settings → Sync lists it so you can fix it. One that arrives from another
computer looking like one is kept aside, never shown to an agent, and listed
there for review. Turning sync off stops it; every computer keeps what it has.
Signing in to another account on a computer never sends the first account's
notes to it unless you choose "Copy my memory into this account".

### Secrets you give an agent

When an agent asks for a secret in a private card, what you type travels from
your device to your computer end-to-end encrypted, like your prompts, so the
relay cannot read it. Your computer writes it to a file only your account can
read, for the agent's commands, and deletes it after 24 hours. It is not saved
in the thread, its history or the logs, and a phone alert for the card carries
only the thread's title and that it needs input. When you use a 1Password
reference (`op://…`), your computer reads the value from 1Password when it needs
it and keeps it only in memory; nothing about it reaches the rein server.

## What we don't collect

- Your prompts, the agents' replies, their reasoning, tool output, diffs, file
  contents or terminal output, when they travel between your phone and your
  computer. Those are end-to-end encrypted (see Encryption), so the relay can't
  read them.
- Your AI provider API keys or passwords. These stay on your computer.
- Your location, contacts or photos. The phone app uses the camera only to
  scan a pairing QR code. The image is read on your phone and never uploaded.
- Analytics, advertising identifiers or crash reports. rein has no analytics,
  ads or tracking, and does not sell or share your data for advertising. You can
  have your own computer send timings and error counts to a monitoring service
  you choose. That is off until you set it up, never includes prompts, replies
  or file paths, and never comes to us.

## Where it goes

- **The rein server.** The relay and its database run on a server the
  developer rents and operates. Your account data is stored there.
- **OrbitID (orbit.spwnd.dev).** Signing in goes through the developer's own
  OrbitID sign-in service. It holds the account you sign in with (such as your
  email address) and passes your identity to rein.
- **Apple Push Notification service** (iPhone) and **Google Firebase Cloud
  Messaging** (Android), only if you turn on phone alerts. They receive your
  phone's push token and the alert text: a thread title, a project folder name
  and a state such as "Needs approval". Apple and Google handle this under their
  own privacy policies.
- **Google ML Kit** (Android only). The Android QR scanner uses Google's
  on-device barcode reader. The image stays on your phone, but Google's library
  may send Google basic diagnostics about the scanner, such as your device
  model, app version and error codes.
- **GitHub.** The desktop app and daemon download updates and release
  information from GitHub. The daemon also asks the public npm registry which
  versions of agent tools are available. When you install or update an agent
  tool from rein, that machine's own package manager (npm, bun, pnpm, Yarn or
  Homebrew), the tool's own updater or its vendor's installer downloads it from
  its usual source, as it would from a terminal.
- **Coding agent SDKs.** When you choose **Check** for a provider SDK, the agent on that computer
  may contact its provider to check sign-in, list models or open a session. When you send a prompt,
  the provider receives the message, attachments and the context its agent reads. Each vendor
  controls its own account, usage reports and session storage.
- **The ACP registry.** When you open the ACP registry in Settings, that
  machine's daemon reads the public list from the Agent Client Protocol
  project's server. If you confirm an install, it downloads the agent from the
  address or package registry shown to you first.

We don't sell your data, and we don't share it with anyone else, except where
the law requires it.

## This website

The rein website has no analytics, advertising, tracking pixels or cookies. It
remembers your light or dark choice in your browser's storage. To show the
current version and download links, your browser asks GitHub's public API for
the latest release, so GitHub sees that request, and downloads come from
GitHub. The site is served by the rein server at rein.spwnd.dev, which may
keep standard access logs (IP address, time and page) for security.

The live demo on the website is the rein app running entirely in your browser
on made-up data. It connects to nothing, and anything it saves stays in your
browser's storage.

## Encryption

Everything between your phone and your computer, including prompts, replies,
files and terminal sessions, is end-to-end encrypted with the Noise protocol.
The keys are set up when you pair or sign in, and the relay never has them. The
relay only sees which devices are connected, when, and roughly how much data they
send. For devices signed in to the same account, your computer accepts the device
keys the rein server vouches for, with no code to compare. That means someone who
took over your account, or the rein server itself, could add a device that reaches
your computers. If you pair over your own network instead, the server is not
involved.
Connections to the rein server use HTTPS or secure WebSockets.

Synced memory and instructions are end-to-end encrypted too, under a key only
your computers hold (see "Syncing memory and instructions" above).

Two features are exceptions, and the server can read what they carry:

- **Guest links** (a desktop Labs feature). When you share a thread with a
  guest through the relay, the thread is passed through the server to the
  guest's browser over HTTPS. It is not stored there, but it is not end-to-end
  encrypted.
- **Skill sync.** Synced skills are encrypted in the database with a server
  key, so a copy of the database alone doesn't reveal them, but the server can
  decrypt them.
- **Phone alerts.** The thread title, project name and state in an alert, and a
  new sign-in's device name and approval code, reach the server readable, so
  it can pass them to Apple or Google. While an alert waits to be sent it is
  encrypted in the database with a server key, the same way as synced skills.

On your phone, sign-in and pairing secrets are kept in the iOS Keychain or the
Android Keystore. App settings stay in the app's own storage on the phone. So the app can open on
your threads before it reconnects, each device (phone, desktop app or browser) also keeps a copy,
in its own storage, of what each of your computers last sent it:

- the thread list: each thread's title, status, project and workspace folder, branch, model,
  usage, flags, any limit it hit (with its message and reset time) and what it waits on (a pull
  request's repository and number, how many sub-agents, when it wakes up, or the kind of a
  background task, without its description); the computer's list of hosts (name, platform,
  agents, whether online, whether you left it switched on, when last seen); and where in the
  computer's history the copy left off;
- for up to 50 recently opened threads per computer: the messages, with each attachment's name,
  type, size and where it is stored on the computer; plans, errors and delegated-task text; for
  each approval, its kind, choices and your answer, and the question, plan or file change it asked
  about (with the change's reason and file paths); each tool call's name, status, start and end
  time and a short result count (lines changed, matches found, tests passed), and for a tool that
  reads, edits or searches files, the file path or search pattern; and the paths and line counts
  of files a turn changed;
- the images in those threads that you have looked at, so they show again after a restart and
  without a connection: up to 64 MB on a phone and 128 MB elsewhere, each at most 8 MB. The saved
  message keeps each image's content address to find it here. Images
  from the computer the app itself runs on, and from one you added over SSH, are not kept;
- the widgets your agents keep for the phone's home screen: their text, when it changed and the
  thread that keeps each. The phone app also puts this where its own widget can read it.

Message text is kept as written, except that anything in it, or in a path, that looks like a
password, key or token is replaced with "[redacted]". Tool arguments, tool output, the text of
command and permission approvals, messages still being sent and guest messages are never saved.
Beside it, each device keeps the names, network addresses and public keys of the computers on your
account that it connects to, so they are listed before rein-connect answers.
The copy never leaves the device. It is deleted when you sign out or delete your account, when you
remove, replace or leave a computer or pairing, when your account says the computer is gone, and
after 30 days unused. When a computer refuses the device, its copy is hidden at once and deleted
after 7 days, unless the computer accepts the device again before that. Replies and drafts you wrote
for it are kept until you discard them or it accepts the device again. Switching a computer off
removes only its widgets from the home screen; the rest of the copy stays.

Each device also keeps, in its own storage and as you wrote it, what you typed and have not sent or
saved: drafts of messages with their attachments, and from the IDE:

- **unsaved file edits:** the whole text of the file as you changed it, the version it is based on,
  the file's path and its git branch;
- **review comments you have not sent,** with the lines they quote, the file's path and what you are
  still typing.

This work from the IDE never leaves the device and is not encrypted by the app. An edit goes when
you save it or close the file without saving, a comment when you delete it or when it is in the
draft of your message. A short code made from the comment and its words, which shows neither, stays for
30 days, so that another window does not add it a second time. Signing out deletes all of it. What is still
open in the page of this device's own computer, or of one paired with it, is kept anew from then on. Removing a computer on this device deletes
that computer's. If the browser refuses that deletion, what is left goes as old work does: anything
unchanged for 30 days is deleted when the app starts, and once an hour while it is open. For a
computer that refuses the device, that left your account in another way than on this device, or whose
direct pairing you replaced with another one, the version an edit is based on and the quoted lines
are deleted with its saved threads, and your own text stays for those 30 days. The app then lists it
for you to copy or discard, with the drafts, replies, answers and other text you did not send there.
No work from the IDE is kept for a computer you added over SSH.

To know which computer your drafts and other unsent text are for, the device remembers the name of
each computer it connected to, with its public key, its id in your account, or the id of the SSH or
WSL connection. For one at a plain address it is a random id that computer gives itself. It forgets
a computer that it has not reached for 30 days, unless text, files or chips for it are still there.
It looks for such computers when the app starts, and once an hour while it is open.

Signing out does not delete message drafts, prompts you stashed, replies that were not sent, and
comments you have not posted. They stay on that device until you send or discard them; all but
stashed prompts and started reviews go after 30 days. To tell what an older version kept for you
from another person's, the device remembers when you last signed out and its own id in that account.
Your recent thread searches are deleted when you sign out.

An edit or a comment that looks like it holds a secret is not stored. The app goes by the name of
the file (such as `.env`, `.git-credentials` or a key file) and by the text (such as the first line
of a private key, or a common kind of token or password). A renamed file counts by its old name too:
once a diff shows that name, an edit stored before is deleted. The app cannot recognise every
secret, so one in an unusual form can be stored with the rest. A comment you add to a message's draft
is kept with that draft as it is.

## Retention and deletion

- **Signing out** of the phone app ends that device's session and removes its
  push registration.
- **Turning off Device notifications** removes your phone's push
  registration.
- **Revoking a device** (Settings → Connect) ends its sessions, removes its
  pairings and push registration, and cuts it off from your computers.
- **Account limit snapshots** are deleted after 24 hours. Pairing codes stop
  working after 5 minutes, and an unused code is deleted a day later.
- **Sign-in sessions** expire 30 days after a device last renewed them, and are
  deleted, with the IP address and user agent recorded for them, a day after
  that. Unfinished sign-ins are deleted a day after they expire.
- **Synced memory and instructions** stay on the server, sealed, until the
  vault is reset or your account is deleted; turning sync off stops new
  changes but deletes nothing. A deleted note stays only as a sealed marker
  that it was deleted, so a computer that was off deletes it too. Revoking a device deletes the keys
  sealed to it; computers that remain move to a new key for new changes, but a
  revoked computer keeps what it already received. Deleting your account
  deletes all of it from the server.
- **Everything else** in your account is kept while your account exists.

### Deleting your account

In the rein app (phone, desktop or browser), go to **Settings → Account & relay →
Delete account** and type `DELETE` to confirm. rein-connect immediately deletes
your rein account and everything it stores for it, in one step:

- your sign-in record;
- every device and computer link (each is signed out at once);
- pairings;
- phone alert registrations;
- usage history and account limits;
- synced skills;
- your security log.

The relay's database isn't backed up on a schedule; a copy made for maintenance
is deleted within 30 days. Deleting your rein account doesn't delete your
OrbitID sign-in account, which you may use elsewhere, and signing in to rein
again starts a new, empty account. Data on your own computers (threads,
projects, settings) stays there until you delete it.

If you can't use the app, email cnguyen@spwnd.dev from the address you sign in
with. We'll delete your rein account within 30 days and confirm by email, and we
can also delete your OrbitID account if you ask.

## Children

rein is a developer tool and isn't meant for children. Don't use it if you are
under 13 (or under 16 where your local law sets a higher age). If you think a
child has given us data, contact us and we'll delete it.

## Running your own relay

rein is open source, and anyone can run their own relay and sign-in service.
If you connect the apps to someone else's relay, that relay's operator, not us,
decides what happens to the data described here. This policy covers only the
service at rein.spwnd.dev.

## Changes

If this policy changes, we'll update this page and its effective date. If a
change affects how your existing data is used, we'll say so in the release notes
before it takes effect.

## Contact

Questions, requests to see or delete your data, or concerns:
cnguyen@spwnd.dev.
