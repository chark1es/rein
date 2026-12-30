# Changelog

All notable changes to rein are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses semantic versioning.

## Unreleased

### Added

- **Your unsaved work stays.** Unsaved edits in the IDE and review comments you have not sent, on
  local changes and on pull requests, survive a reload or restart. rein never overwrites a file that
  changed meanwhile, and says when an edit was begun on another branch. Work that looks like it holds a
  secret is not stored.
- **Words for a computer you lost.** If a computer refuses this device or leaves your account, you can
  copy or discard what you wrote for it, from a notice after the thread list.
- **Answered questions** stay in the conversation, with your answer.
- `⌘G` / `Ctrl+G` steps through Find.
- **Conversations that cannot be read** no longer keep rein from starting. The sidebar and the phone's
  inbox name them, and you can see why, export what can be read, or try again. Nothing is deleted.
- **More conversations to import.** rein finds compressed Codex conversations (where the computer has
  `zstd`) and older ones behind unusable files, and keeps separate clones of one repository apart.

### Changed

- **A more organized Settings.** Settings, MCP servers and Skills put each section in one soft panel,
  with no boxes or divider lines. Headings and rows share one left edge, and dropdowns and fields line
  up in one column. Agents show their logos. The high contrast theme and the system's more-contrast
  setting keep an edge on every control.
- **Phone alerts.** Saved threads and projects stay visible while machines connect. Tap the
  status icon in the top right for details or to retry. You can dismiss any toast, including
  progress updates, without interrupting the work.
- **Account limits.** Desktop and phone now show linked accounts together by provider across
  machines and proxies. Turn off **Group accounts by provider** in Settings to see separate rows.
- **Rein Connect reuses live relay connections.** Two sessions can share a connection.
  The app retries when a computer comes back online. If a computer's first network address for
  the relay stalls, it tries the next one after a quarter of a second.
- **Rein Connect adapts to slow networks.** The app gives slow replies more time to arrive.
  Both ends adjust how often they retry to reduce duplicate traffic. File transfers
  start small and send more at once as the link allows. Update rein on your computers
  too for the full benefit.
- **Conversations use less data on slow connections.** The app skips reading ahead in the
  inbox and requests six recent turns when opening a long thread. Scroll back or tap
  “Show earlier messages” for more. The conversation on screen gets priority on reconnect.
- **Thread actions show at once.** Settle, pin, snooze, rename, archive and group changes show the
  moment you press, and reach the computer in that order. If it refuses, the thread goes back and rein
  says why. A new permission mode shows as on its way until the computer confirms it.
- **Nothing moves by itself.** Buttons keep their width, lists keep room for their scrollbar, dialogs
  and Settings keep their place while they fill in, and a thread no longer jumps when a reply ends or
  your message is confirmed. Notices float instead of pushing the page down.
- **Every computer at launch.** All your computers and their saved threads show as soon as rein
  opens, also offline, with the images you looked at. Short connection drops no longer change the open
  thread, the message box or approvals.
- **Changes and Files keep up.** The Changes tab keeps its diffs and your place while an agent works,
  and the Files tab shows files as agents create and delete them. Rewritten files keep the lines that
  survived visible in the diff.
- **Pull requests and Issues** open with your last list, filter and place, and refresh behind them.
  Merge, Approve, Reply and Re-run act only on what the page has really read, and on the account that
  was on screen when you pressed. Coming back to a pull request, Merge and Approve wait until its diff
  has been read again.
- **Approve and Deny by keyboard** never act while you are in a text field. Press `Esc` first.
- **Open a thread and type.** On a desktop the caret is already in the message box, and sending takes
  you to your message. `↑` recalls prompts from the whole thread, and `@` finds names with spaces and
  accents.
- **Reading place.** Lists, tabs and threads come back where you left them, also when a panel changes
  the width of the text. Next and Previous thread bring the row into view.
- **Less work for long threads.** Sending, streaming replies, opening a long conversation and forking
  no longer go through everything that came before.
- **Starting rein.** The desktop app uses your saved shell environment and refreshes it behind. Phones
  follow the system's light or dark look from the start, with subtle haptics where the system has them
  on.
- A computer that refuses this device has its threads hidden, not deleted. They come back when it
  accepts the device again, or are removed after 7 days.
- **Typing, Stop and approvals stay free** while files, Git, pull requests or trackers answer slowly.
- **Git acts on what you confirmed.** Commit, push and pull requests go only to the branch, commit and
  destination that were on screen. If something changed, rein says what and lets you look again. When an
  answer is lost, it says that it could not confirm the push or commit, not that it failed.
- **Work goes to its own computer.** A waiting reply, a start or a draft goes only to the computer it was
  written for, and is sent once, also with two windows open or after an update. After a restored backup rein
  asks first in most cases. A message that was not sent says why. Signing out clears the account's saved
  threads, images and unsaved edits, and keeps what you have open on your own computer.
- **Pull request watches** tell an agent of each check, review and merge once, also after a restart, and
  wait for workflows that GitHub still has in line.
- **Scheduled tasks** survive restarts without running twice. A one-time task that could not start is tried
  again, and pauses after repeated failures.
- **Search** opens the very message it found, and finds more accented and Greek text and either kind of
  apostrophe. File suggestions appear while a large project is still being scanned.
- **Terminal.** Closing a running one asks first. A paste runs once, and is dropped instead of run late when
  the connection was lost. One that arrives right after you cancelled it is offered in a notice.
- **Requests that move up.** Approve, Confirm and the like ignore a press in the first moment after another
  request made room, so it never counts for the wrong one.
- **Revert all** says how many of the files you have not been shown yet.
- Settling a thread with the new-thread draft open leaves the draft open.
- Every icon button shows rein's own tip, also to say why it is off.
- Android: rein stops redialling while put away, unless a reply, new thread or upload is waiting.
- Screen readers hear replies, approvals and the end of a turn while you read further back.

### Fixed

- The phone inbox no longer scrolls past empty space when only the Settled heading is visible.
- Starting the app no longer replaces the account client while the first relay connection is opening.
- Large attachments now fit the secure connection's frame limit. Smaller upload chunks on slow
  links help replies keep moving while files are being sent.
- Keyboard focus never lands by itself on a button that approves, sends, merges, deletes or reverts.
- What you write or attach while a message is being sent stays for the next one. Dictated words go to
  the text they were spoken for, and undo works after you leave a thread and come back.
- Replies waiting to be sent are no longer lost when the browser fails to read its storage once.
- Forking a conversation, asking a side question or pressing Continue after an edit no longer brings
  back the messages you took back.
- If Stop's hold on automatic work cannot be saved, rein says so and tries again.
- Holding a shortcut no longer repeats it, and shortcuts no longer reach the thread behind a dialog,
  menu or draft. Typing with AltGr never triggers one.
- Confirming a Japanese or Chinese word with Enter no longer submits, comments or navigates.
- Opening a thread no longer starts a hidden shell. Scrolling back during a reply works with the
  scrollbar.
- Unsaved edits in Settings survive a dropped connection, and threads on other computers stay live
  after one.
- Signing out or removing a computer in one tab also counts for other open tabs. A tab left open for a
  long time keeps a renewed sign-in.
- Saving a scheduled task no longer switches it back on after you paused it elsewhere. Changing one
  project setting keeps those set on another device.
- Settings → Access says when outside agents could not be read, instead of loading forever.
- Command output that redraws a line with tabs shows its final state. Terminal links open the right
  file in folders with spaces.
- Snoozing is right when the clocks change, and browser alerts go away once you open the thread on
  another device.
- The web app recovers when its code fails to load.
- Linux opens even when a link-registration helper hangs, and Back on Android 8 to 11 keeps the inbox.
- What you had staged survives a commit that a hook refuses. A commit of staged files stops when one of
  them has newer edits than the ones shown, and a generated message is written from the same files.
- Before a pull request from a new branch, rein says when it also commits your changed and new files.
- A file that is too large to show is no longer drawn as deleted, and Revert leaves it alone.
- OpenCode keeps replies, questions and approvals after a lost connection.
- Dictation set to stay on this computer never goes to an outside service because a model is missing.
- Questions that Codex marks as secret are asked on a private card, not in the conversation. Older answers
  that may be secret are hidden.
- After a double click or a held button, Approve, Start and Discard act only on what you pressed them for.
- With several accounts on a code host, an issue is changed only as the account its project uses now.
- When you lose access to a repository, its issues and pull requests disappear from the page.
- File rewind works on drives with fixed permissions, and keeps edits made meanwhile, also after an
  interruption.
- Removing a code host or tracker account takes effect at once, also while a change with it is running.
- An unsaved edit of a queued message shows in every window, and comes back as a draft if the message starts
  without it. A review comment changed in two windows keeps both texts.
- A double click on Settle, Un-settle or Wake acts on one thread, and undo takes back what you did last.
- Dialogs for MCP servers, skills and `rein.json` approvals stay with the computer they were opened for. An
  import of several MCP servers does as well, and names the ones rein already has.
- Two scheduled tasks with the same prompt keep their own models.
- A window left open across a sign-out asks to be reloaded before it adds or removes a computer. Unsent text
  from an older version comes back when you sign in to the same account again.
- An interrupted clone is cleaned up only when everything in it comes from Git, and can be cloned again under
  the same name.
- An agent that continues a project's latest conversation never gets an older one by mistake.

## 2.10.0 — 2026-12-28

### Added

- **Council review.** Choose a panel of coding agents and text generators under Settings →
  Sharing & access. The optional [council tool](docs/mcp.md#council-review) returns each
  reviewer's score and feedback and passes only when every reviewer meets your threshold.
- **Connect more forges.** Settings → Forges takes Bitbucket Data Center servers, GitCafe and Cursor
  Origin, for pull requests, checks and comments. TanStack Source is there too as a private beta, off
  unless the daemon starts with `REIN_TANSTACK_SOURCE=1`. See
  [Additional forges](docs/additional-forges.md).
- **More coding agents.** Settings → Harnesses can add GitHub Copilot, Cursor, Kiro, Pi, Muse Code and
  fx. Copilot, Cursor and Muse Code have [native SDK options](docs/provider-catalog.md#vendor-sdks)
  alongside their CLI integrations. The ACP registry shows the source and commands before installation.
- **Manage rein across a company's computers.** An administrator's file sets defaults and locks
  settings, chooses which agents run, adds shared ACP agents and decides how rein updates. Settings →
  General → About says who manages the computer. See `docs/managed-deployments.md`.
- **Control rein from the terminal.** Use `reind` to read and start conversations, send follow-ups,
  manage projects, inspect usage and generate a local diagnostic summary. These commands and
  `reind workflow` work on the computer the daemon runs on, and check that it is your daemon before
  they send the access token. A daemon from before this check is refused: update it, or restart it
  after an update. See [CLI commands](docs/cli-control.md).
- **Transcribe on your computer.** Download and choose a local model in Settings → Voice.
  The host can then transcribe without sending recordings to a speech service.
- **Open a conversation in its own window.** In the desktop app, choose **Open in new window** from a
  thread's menu. The window keeps working while the main one shows something else.
- **Move through a long thread.** A minimap beside the conversation marks each turn, with buttons for
  the previous and next one. A phone shows the buttons.
- **Share a prompt as a link.** **Copy prompt link** in a new thread makes a link with the prompt,
  repository and model. Whoever opens it reads it first and chooses where the draft opens. Nothing is
  sent, cloned or added until they press Start.
- **Send telemetry to your own collector.** A `telemetry.json` file in the daemon's data folder exports
  traces, metrics and logs to an OpenTelemetry address you name. It is off by default and never
  includes prompts, paths or keys.
- **Have replies read aloud.** The speaker button under a reply reads it with a voice from your
  device. Pick the voice and speed in Settings → Voice.
- **Dictation writes names your way.** Settings → Voice keeps preferred spellings for each project,
  including what dictation tends to write instead. Filler sounds such as "um" are taken out on your
  device, with a switch to keep them.
- **Clean up transcripts with a model you choose.** It fixes punctuation and misheard words before the
  text reaches your draft. It is off until you pick a text generator for it in Settings → Voice.
- **Work with stacked pull requests on GitHub.** A pull request that builds on another shows its
  stack: open any layer, rebase the whole stack at once, or merge it from the bottom up to the layer
  you choose. Nothing changes if someone pushed since you looked, and you see what happened to each
  layer.
- **Work with several repositories as one project.** Settings → Projects lists other repositories and
  folders for each project, and says whether agents may change them. A new worktree thread gets its own
  copy of each repository you choose under **Folders**.
- **A moved thread keeps its subagents' reports.** After a move to another computer, the Subagents tab
  still shows what each finished subagent was asked and reported, and whether its branch came along.
- **Agents can show interactive pages in the conversation.** Charts, diagrams and small tools appear
  under the agent's call and follow your theme. A page has no network and no access to rein. The
  agent can check its page first, with a picture, its size and the console, when the computer has
  Chrome, Chromium, Edge or Brave.
- **A browser on a server.** Settings → Labs → **Browser on this computer** runs a browser on a Linux or
  Mac computer, and the Browser tab shows it live in the web app and on Linux. Agents use it when no
  desktop app has a browser open. It needs Chromium, Chrome or Edge there.
- **Browser profiles you sign in to.** That browser can keep profiles. Each starts empty, you sign in by
  hand, and agents can use one only after you allow it for that profile. You can preview and import
  appearance, language and time zone from a preferences file. Sign-ins stay in their original profile.
- **Agents can record a browser tab** and attach the video to the thread. The time you have control is
  left out.
- **Tap and type in iOS Simulators.** With `serve-sim` on the Mac, the Device tab and agents can tap,
  swipe, type, press Home and rotate.
- **Use devices on another computer.** Settings → Labs → **Device hosts** adds a Mac or Linux
  computer reached over SSH, and its simulators, emulators and phones join the Device tab.
- **Use Expo cloud simulators and Simlock pools.** Settings → Labs → **Cloud devices and pools** adds
  either with an access token and limits you set. Their devices join the Device tab. rein asks before it
  starts one that Expo bills, and agents can't start one unless you allow it.
- **Agents can open and close devices.** An agent can start a device, show it in its thread's Device
  tab, and use `agent-device` on it to launch apps, open deep links and read the screen.
- Full-access agents can review and merge pull requests, inspect CI logs, coordinate
  threads, send attachments and stop Claude background workflows. Repository actions
  and thread coordination each need permission in Settings. Both start turned off.
- Agents can give a subagent a title, a role, plan mode or a stricter permission mode, and run it
  on one of your configured ACP agents. A retried request no longer starts a second subagent.
  The Delegate dialog offers the same choices.
- Agents can change rein's theme, your own theme's colours and what the sidebar shows, when you ask
  them to and allow it in Settings → Access. The app offers Undo after each change.
- **Create an issue from the Issues page.** Choose **New issue** to file one in a project's repository
  or its Linear team, with labels and assignees.
- **Work with Jira Cloud issues.** Connect a site in Settings → Source control & issues and choose a
  Jira project for each project. Its issues join the Issues page and agents' issue tools: list, search,
  read, file, edit, move, comment and link. In Jira Service Management you choose for every comment
  whether it is an internal note or a reply to the customer, and a refused internal note is never
  posted publicly instead.
- **Save issue filters by name.** Saved filters keep the filter and search text, work in every
  project and appear on every device that uses the computer.
- Agents can list, read, create, comment on, close and link issues when you allow it in Settings.
- **Agents can run your workflows.** They can start and follow runs, send signals, retry a failed
  step, withdraw a question, cancel a run and keep small values for a workflow. They cannot answer a
  question for you. Turn on **Manage workflows** in Settings → Sharing & access; Workflows must also
  be on in Labs.
- Pull request watches report checks waiting for approval, missing checks, branches
  behind their base, queue removals and meaningful edits to discussion. Routine
  progress messages from review bots stay quiet.
- **Look back on your year.** The end of the Usage page opens a year in review across your connected
  computers: turns, tokens, your biggest month, your longest streak and what did the work. It says
  which computers it could not count. You can save or share a picture, made on your device, without
  computer names, threads or prompts.
- **Agents can keep widgets on your phone's home screen**, on Android and iOS 17 or newer. You
  approve each new one, place it yourself, and can remove it in Settings → Notifications. They show
  nothing while the phone is locked. Turn on **Manage home screen widgets** in Settings → Sharing & access.
- **Set up a worktree before the agent starts.** `"async": false` on a `rein.json` setup action makes a
  thread's first message wait for it.
- **Open a page when an action launches.** `"autoOpenPreview": true` opens the action's `previewUrl` once
  its server is up.
- **Make and remove worktrees your way.** `worktree.create` and `worktree.remove` in `rein.json` replace
  rein's own steps after you approve them. See `docs/project-config.md`.
- **Name branches by kind of work or by your own rules**, in Settings → Worktrees: `fix/…`, `feat/…`, or
  names a model writes from your instructions.

- **Workflows can run other workflows, sleep, wait for signals and retry a step.** A step can start
  another workflow and use its result, wait for hours or days, or wait for a named signal with typed
  fields. `retry` runs a failed step again after a pause, and questions can time out. All of it
  carries on after a restart. Tag runs and give them a subject to find them later. See
  `docs/workflows.md`.
- **Workflow agent steps can do more.** A step can run on one of your linked computers, go on in a
  thread that already exists, return a result that rein checks against a schema and has corrected
  when it does not fit, and stay open until a pull request or background work has come back and gone
  quiet.
- **Workflows can start on a new issue or pull request, without a webhook.** Add
  `on = ["issue_opened"]` and a `project` under `[trigger]`; rein checks that repository with the
  account you already added. The issue is linked to the threads the run starts.
- **Pick up a pull request review where you left it.** Mark files as viewed and they stay folded when
  you come back, until their diff changes. **Write guide** asks a model you choose to put the files in
  reading order and say what to check, and tells you when the pull request has moved on.
- **Filter the pull request list and save views.** Search and filter by checks, review or draft, then
  save the view by name on this device.
- **Close several pull requests at once.** Drag from a row's Close button over the others. rein lists
  them and asks first, and shows any refusal on its own row.
- **Review pull requests in rein.** On GitHub, GitLab, Gitea and Forgejo, choose a line number in Files
  to draft a comment, then approve, request changes or comment. Drafts stay on your device until you
  submit. You can also edit titles, descriptions and comments, react, and change reviewers and labels.
  GitHub and GitLab can resolve and reopen discussions.
- **Merge and manage pull requests without leaving rein.** On GitHub, GitLab, Gitea and Forgejo, the
  pull request page now merges with a method the repository allows, turns auto-merge on or off,
  switches a draft, closes and reopens, updates the branch and deletes it after the merge. GitHub
  and GitLab can also revert a merged pull request and leave the merge queue. GitHub can approve
  workflow runs from forks. Only actions your account can take right now are shown.
- **Use another computer's account for pull requests.** When the computer in use has no access to a
  repository, pick a connected one that does under **Computer** on the Pull requests page. Reads,
  comments and merges go through it, and its token stays there.
- **Open CI artifacts from a pull request.** On GitHub and GitLab, the pull request page's new
  **Artifacts** tab lists the files CI made for each commit and shows HTML reports in a sandbox
  without network access. A fine-grained GitHub token needs **Actions: read**.
- **Archive a thread to take it out of the sidebar and keep its history.** Choose **Archive thread**
  in its menu. Settings → Threads → Archived threads lists them, with **Restore**. Agents can
  archive and restore threads too, and mark one unread.

- **Agents can do more in the built-in browser.** They can answer dialogs, hover, drag, press keys,
  choose from dropdowns, scroll, wait for a change, resize the page, switch it to light or dark, and
  upload files attached to their thread. Running JavaScript has its own switch under Settings →
  Labs → Agent browser access, off by default.

- **New threads can start on your freest computer.** Turn on **Choose the computer automatically** in
  Settings → Threads for projects that are on several computers. Each computer can be preferred or
  left for you to choose, and the draft's **Computer** menu still overrides it. Agents can read how
  much memory and CPU your other computers have free, when you allow it on both.
- **Share into rein from other Android apps.** Pick rein in the share sheet for a link, text, a screenshot or
  up to 10 files, then pick a project: it lands in a new thread's draft, and nothing is sent until you
  press Start. A share waits while no computer is connected, and survives the app being closed. Needs
  the new app from the store. iPhone comes later (ADR-270).
- **Share or save an image from the viewer.** On a phone it opens the system's share sheet, which includes
  Save Image. On a desktop, images an agent showed now have Download too.
- **Take a photo while attaching on Android.** The attach button offers Take photo beside Photos and files.
- **Finished worktrees can clean themselves up.** Settings → Worktrees → Clean up finished worktrees
  removes the folder of a worktree rein made, once its threads have been settled and unused for the days
  you choose and its last commit is merged, squash merges included. It is off by default and set per
  computer. Files git ignores, such as `.env.local`, are lost with the folder; the branch stays, and a
  message in the thread checks it out again. The page lists what was removed and why the rest was kept
  (ADR-267).
- **Sign in to MCP servers that need it.** A hosted server that wants a sign-in instead of a token now says
  Needs sign-in in Settings → Tools → MCP servers. Sign in once there and every agent on that computer can
  use it; rein renews the sign-in by itself. It works from your phone or another computer too: paste the
  address your browser ends on. The sign-in stays on the computer that runs the server (ADR-265).
- **Mermaid diagrams in replies.** A finished `mermaid` block is drawn as its diagram, in light or dark.
  Diagram and Code switch between the drawing and its source, which stays when a block cannot be
  drawn (ADR-272).
- **Browser tabs save downloads.** A file a page sends goes to your Downloads folder, and the tab offers
  to show it. Agents' tabs still refuse downloads, and now say so instead of doing nothing (ADR-259).
- **Shortcuts work while a browser page has the keyboard.** `⌘L`, `⌘R`, `⌘T` and `⌘W` (Ctrl on Windows)
  reach the address bar, reload, and open and close tabs, and the command palette, thread, panel and
  terminal shortcuts run as they do elsewhere (ADR-259).
- **Agents can press keys, scroll and wait for text in a browser tab**, and see the page's errors in its
  snapshot, so a blank page tells them why (Labs, ADR-259).
- **Agents can start an emulator or Simulator and press Back, Home and Recent apps** (Labs).
- **Allow a Claude tool for the rest of the session.** An approval can now remember a command pattern,
  a tool, or edits in one folder, so Claude stops asking for the same thing. The button says exactly
  what is remembered, on the desktop and on the phone. Approve still allows one call.
- **Your computer stays awake while agents work.** It no longer goes to sleep on its own in the middle
  of a turn, so you can start work, walk away and follow it from your phone. It may sleep again a minute
  after the last agent stops, or while agents only wait for you. The screen still turns off and locks,
  and closing a laptop's lid still puts it to sleep. Turn it off per computer in Settings → Threads →
  Sleep. Not available inside WSL.
- **rein asks before quitting while agents work.** Quitting stops the agents on this computer, and
  `⌘Q` sits beside `⌘W`. Keep running puts the window away instead. Press the shortcut again to quit.
- **A pull request your agent opens is linked to its thread.** When an agent runs `gh pr create`,
  `glab mr create` or `tea pr create`, the thread shows the pull request and can watch it. Before,
  only rein's own button did this.
- **Merge, approve and close pull requests from rein**, on the desktop and on the phone. A pull request's
  page can merge it, approve it or request changes, close and reopen it, mark a draft ready and resolve
  review conversations. It offers the merge methods your repository allows, and says in words why
  something is unavailable. A merge asks for a second press after a short pause, so a double tap or a held
  key never merges, and nothing happens when new commits arrived since you looked. Agents cannot use any of this (ADR-266).
- **Start work on an existing pull request.** **Work on this PR** starts a thread at the pull request's
  commit, on a new branch in its own worktree, and links the two. Your local branches stay as they are,
  and code from a fork runs nothing by itself, also when its worktree is restored, forked or moved to
  another computer, until you choose Run setup in the thread's menu. Until then git runs none of its hooks
  and filters, your own credential helpers and ssh command run from your home folder, and Claude Code, Codex and OpenCode start without the project's own settings, hooks, plugins
  and MCP servers. Formatters and language servers that would run the fork's own packages are off, too.
  Antigravity and ACP agents cannot leave those out, so they do not start there. A draft you already have
  for the project goes to its stash first (ADR-266).
- **The pull request list shows how checks and reviews stand.** Checks show on GitHub; the review
  state shows on GitHub, Bitbucket and Azure DevOps.
- **Hand one review conversation to an agent.** The button on a conversation now sends that
  conversation, not the whole pull request.
- **Remotes such as `git@github.com-work:…` and `ssh.github.com:443` work**, and GitLab's
  `altssh.gitlab.com`. Projects cloned that way get pull requests and issues without a host file.
- **Open a pull request from your default branch.** Pushing to `main` still asks first, and now also
  offers Create branch & open PR: your changes move to a new branch, named after the thread, and
  rein commits, pushes and opens the pull request from there.
- **Pull from the git button.** A branch that is only behind its remote offers Pull, which
  fast-forwards and never merges, rebases or stashes. rein now checks the remote when you open the
  git menu or come back to the window, so "behind" is current. That check never changes what an agent's
  `git push --force-with-lease` compares with.
- **Choose which files to commit.** Each file in the Commit, push and PR panel has a checkbox, and
  Generate describes only the files you keep. rein checks what git is about to record: if a file you left
  out would come along, for example because a folder took a deleted file's place, it names the file and
  commits nothing. Files your own hooks stage are still committed.
- **Find any file by name.** `@` in the composer and the filter in the Files tab (`⌘P`) now look
  through the whole workspace, however deep, instead of the first 3,000 files or the folders you had
  open. Needs this version on the computer the files are on.
- **Find in a file.** `⌘F` (`Ctrl+F`) in the IDE finds and replaces in the open file.
- **Download files up to 50 MiB from another computer.** Files in the Files tab were limited to
  360 KiB. In the phone apps, Download opens the share sheet.
- **Paths in an agent's inline code open the file.** `src/http.ts:42` in a reply opens the IDE at
  that line, like a link.
- **Hide whitespace changes in a diff.** The `¶` button in the diff bar treats reindented lines as
  unchanged.
- **Reclaim space from a large thread history.** rein already removed what it no longer needs from the
  history, but the file never got smaller. When at least 512 MB and a quarter of it are unused,
  Settings → Threads → Storage offers **Reclaim space** for that computer. No thread or message is
  deleted. New messages wait until it is done; your threads stay readable on every device. New installs
  give the space back on their own.
- **Choose the reasoning effort of a scheduled task.** Settings → Scheduled tasks offers the levels the
  task's model has, and Fast where the model has it. Leave the effort at Not set and a thread keeps its
  own level.
- **Filters for webhook tasks.** Choose which deliveries start a run, such as `body.action` is `opened`,
  so a GitHub hook no longer starts an agent for every label and push. Everything else is answered and
  ignored, and the task shows how many. Needs this version on the computer that runs the task (ADR-268).
- **Send terminal output to the agent.** Select it and choose **Add to chat**: it lands in the thread's
  draft as a code block.
- **File positions in terminal output are links.** Click `src/app.ts:12:5` to open that line in the IDE.
- **Find in the terminal from the keyboard**: `⌘F` on a Mac, `Ctrl+Shift+F` elsewhere. It searches as
  you type and shows which match you are on.
- **Terminals work with screen readers.** Turn on Settings → Appearance → Terminal text for screen
  readers.
- **A thread goes on after its worktree was removed.** The next message checks the same branch out in the
  same folder, with its submodules and the project's setup actions. A strip above the composer says the
  worktree is gone and offers **Restore now**. When the branch was deleted but its last commit is still in
  the repository, it offers **Recreate branch**. rein never takes another worktree for the thread's. If a
  crash cuts a restore short, rein touches nothing in the folder, and you choose: **Use it as it is**,
  **Remove anyway** or **Move to project**. Threads from
  older versions go on in their worktrees, also after you moved the repository and ran `git worktree repair`,
  and so do their forks and side chats.
- **Mute finished turns on your phone.** Turn off **Finished turns** in Settings → Notifications on the
  phone, and it only alerts for approvals, questions, failures and limits. Your other phones keep their
  own choice. On Android, a muted finish quietly removes the thread's live notification or answered
  "Needs approval"; that part needs the new app from the store. A self-hosted Connect server needs this
  version (ADR-269).
- **Find on page in the Browser tab.** `⌘F` (`Ctrl+F` on Windows) or the magnifier searches the page as
  you type; Enter and Shift+Enter, or `⌘G` and `⇧⌘G`, go through the matches. On Windows it also counts
  them (ADR-271).
- **Adding a computer over SSH suggests your hosts.** The server field offers the hosts of your
  `~/.ssh/config`, including the files it includes. You can still type any host (ADR-271).
- **Limit how many subagents a thread runs at once.** Settings → Threads → Subagents sets the most each
  thread may have at work at the same time, on all your computers together. It is off by default and set
  per computer. At the limit an agent is told to wait for one to finish, and so are you in the Delegate
  dialog. Subagents an agent runs inside itself, such as Claude Code's own Task tool, are not limited
  (ADR-273).

### Changed

- **A device you pair gets full access unless you limit it,** as in T3 Code. This is the same for a
  phone, desktop app or browser, however it is added: a code from Settings or `reind pair`, on the
  network or through rein-connect, or signing in to your account. Before, a code from Settings gave
  view and approve only, and your account's devices could never manage a computer. Choose **Read
  only**, or turn single permissions off, when you create the code. A device can only pass on
  permissions it has itself. Devices you paired earlier keep what they had; to change it, remove the
  device and pair it again. Devices on your account get full access once your rein-connect relay is updated, so anyone who
  gets into that account can now also change your computers' settings.
- **New thread is a floating button on the phone,** at the bottom right of the inbox instead of the top.
- **Connecting shows as a small toast instead of a banner,** once it has taken 3 seconds. The desktop
  banner, or the phone's error toast, appears when reconnecting has not worked after 10 seconds.
- **Message boxes stay quiet while you type.** Their edge no longer lights up; the caret shows the focus.
  On a phone, text fields and the new-thread dropdowns now match the controls around them.
- **The Android app works with a self-hosted rein-connect behind a private certificate authority** that you
  installed on the phone. Whoever holds such an authority's key can intercept the app's connection to
  rein-connect, sign-in included, so install only one you control (ADR-270).
- The Android app can be installed on tablets and Chromebooks without a rear camera or a microphone.
- **Attach any file from the picker,** not only images, PDFs and text.
- **Photos from a phone upload faster.** A picture larger than a model can use is fitted on the phone
  first. HEIC photos go up as JPEG where the device can read them, so the agent sees them.
- **Press Send while files are still uploading.** The message goes once they are up, also when you
  open another page meanwhile or the connection drops for a few seconds. If an upload fails or the
  computer stays out of reach, a notice names the thread and opens it. Cancel calls the send off. Your
  draft is kept either way.
- **Dictate for up to 20 minutes** instead of five. A note says when the limit was reached.
- **The desktop window opens at once.** It says rein is starting until this computer's daemon answers,
  instead of showing nothing while a slow shell profile, a data upgrade or WSL holds it up.
- **The desktop window fits half of a laptop screen.** Its smallest size is now 640 × 480.
- **App updates survive a dropped connection.** A download continues where it stopped, and one you
  haven't installed yet is not downloaded again after a relaunch. `reind update` also keeps going when
  the network drops for a moment.
- **News about a watched pull request waits for the agent's turn to end.** It then arrives as one
  message about the current state, also after a restart or when the agent watches the pull request
  again. Before, each change queued a turn of its own.
- **Text from a pull request reaches the agent marked as other people's words.** Titles, comments and
  check names are quoted, so a comment cannot pass for your instructions.
- **A bot's comment is news when the bot rewrites it.** "Review in progress" notices no longer start
  a turn, and the message quotes the words without HTML and badges.
- **An open diff follows the file.** It updates in place while an agent works, and your comments,
  including one you are still writing, move with the lines they are about.
- **rein starts faster on a computer with a long history.** Starting read every tool call ever made in
  every thread. It now reads each thread's saved state and what came after it, also after a crash.
- **Threads waiting for you open faster.** A thread with an open approval, question or guest message was
  read from its beginning to find the card.
- **The thread history grows more slowly.** A finished tool call no longer keeps several copies of its
  input, and an agent that repeats the same report writes it once.
- **Cost estimates use current list prices.** Prices for Claude, GPT and Gemini models come from each
  maker's price page as of 25 December 2026. Changes those pages announce apply from their day on:
  Gemini 3.8 Flash costs half until 1 January 2027. A model without a published price now shows no
  estimate instead of a similar model's price. You can set your own under Usage → Prices.
- **OpenCode's Full access no longer stops to ask.** It now allows every action your `opencode.json`
  does not deny. What you deny there, for all agents or for one, is refused in every mode, also
  when you add it while a thread runs. The other modes always ask before reading or writing outside
  the project folder.
- **A scheduled task waits while you use its thread.** One that continues a thread was skipped until
  its next slot when you happened to be chatting there. It now queues behind your turn, at most once,
  and your turn keeps its own model (ADR-268).
- **A skipped run says the real reason**, such as a usage limit or an approval waiting for you, instead
  of always "The previous run is still working".
- **A subagent finishes when the work it started does.** One that starts its own helper or background
  agent and ends its turn now shows as working, and the parent agent gets its final answer instead of
  "I started two helpers". Waiting counts against the subagent's time budget (15 minutes unless the
  agent that started it asks for more); past it, the parent gets the answer so far.
- **Terminals keep running when you leave the thread.** Opening another thread or page, or reloading
  the app, no longer ends a dev server or a test run: its tab is there when you come back, on any
  device. Only the tab's X ends a terminal. An unused shell still closes after an hour, or about a
  minute after its thread settles.
- **A thread stays open while a command you typed runs in its terminal.** Auto-settle waits for the
  command to end. You can still settle the thread yourself.
- **On Linux, `Ctrl+V` in the terminal goes to the shell**, as in other Linux terminals. Paste with
  `Ctrl+Shift+V`.
- **Snoozed threads finish quietly.** A finished turn in a snoozed thread no longer notifies your
  computer or your phone. Approvals, questions, failures and limits still do. A phone already told that
  the turn is working or waiting for you still hears how it ended, also when rein restarted meanwhile.

### Fixed

- **A message sent just before a restart reaches the agent.** If rein stopped or crashed while the agent
  was still starting, the agent was only told to continue and never saw your message. A queued message
  that was about to start goes back to the queue.
- **Every working agent continues after a restart.** When several worked as rein stopped or updated, some
  ended as failed and stayed that way.
- **The approve and deny shortcuts answer only the request you see.** Pressing one twice, or holding it,
  could answer the next request before it was on screen.
- **Signing out also shuts out your other computers.** They could still reach this one directly, on the
  same network, until it restarted. A computer that waits for approval is no longer let in this way either.
- **Work a limited turn starts keeps its limit.** A subagent or scheduled task started by a workflow step
  or scheduled run with a lower permission mode got the thread's own mode. Such a turn can no longer
  watch a pull request, which would wake the thread in that mode.
- **A subagent that runs out of time keeps its work.** In its first turn, its worktree and branch were
  deleted, commits included. Cancel and Stop still delete them.
- **A new thread offers an agent you just installed,** and the ones on a computer that took a while to
  connect. It said "No harness detected" until rein restarted.
- **A removed device can be paired again** with a new code. It was refused until rein restarted.
- **A reply no longer shows part of its text twice** after you open its thread or the connection returns.
- **A phone's own interface update waits for unsaved file edits** instead of losing them.
- **Diffs show deleted lines that start with `-- `,** such as SQL and Lua comments, and number the lines
  after them correctly, so a review comment lands on the right one.
- **Azure DevOps accounts can be added.** Azure refused the request that checks the token.
- **GitHub's review tools load without the `read:org` permission,** which rein's own sign-in does not ask
  for. A requested team is then not listed.
- **New attachments can be saved on Windows,** and rein no longer risks failing to start there within
  30 seconds of a boot.
- **A damaged Jira settings file no longer keeps rein from starting.**
- **Going back to 2.9.1 works after you archived a thread.** 2.9.1 refused to start. There, an archived
  thread shows as settled.
- **A damaged attachment, usage, memory or workflow database is named** when it keeps rein from starting,
  with its file and what to do. The app no longer restarts rein over and over.
- **A pairing code disappears while it grants more than you ticked.** After you chose **Read only**, the
  full-access code stayed up until the new one came, or for good when it could not be made.
- **A saved approval waits until its command is there to read.** Right after a start it could be approved
  while the command was still blank.
- **Restart to update asks before it closes open terminals.** Quit asks only about running agents, as before.
- **A new thread says when no agent is installed,** also on a phone, with a button to set one up.
- **A long dictation with a model on your computer is no longer thrown away.** It stops after about 13
  minutes, the most that can be sent, and transcribes what you said.
- **Messages you send while a thread loads stay on screen,** and a refused one offers Retry again.
- **Two settings changed quickly on one page both stay.**
- **An issue edit no longer replaces what somebody changed meanwhile.** Nothing is saved, and your text
  waits beside the new version. People assigned to it are not checked.
- **An agent that edits an attached file no longer changes the original,** which other threads use too.
- **A usage limit while an agent starts keeps your message** and sends it once the limit resets.
- **A thread no longer hangs after it met another thread's file rewind.**
- **Raising a thread's permission mode no longer lifts the limit** of work an outside agent left running.
- **Restacking pull requests can no longer make a later forced push delete a colleague's commit.**
- **Import leaves out conversations rein already runs.** Importing one made two threads write to it.
- **Moving a thread to another computer uses one connection** instead of a new one for every piece.
- **Phone alerts are not lost while many agents are busy.**
- **Large skill libraries sync again.** Everything went in one request, and past 16 MB nothing synced. A
  single skill that is too large is named and left out.
- **Saved keys and MCP secrets are found again** when a computer without a keychain gets one later.
- **Merge on GitLab leaves a merge train alone,** a deleted SQL file keeps its name on Gitea and Bitbucket,
  and a tag can be removed from an Azure work item.
- **Agents' device sessions end** when you turn off their access to devices or stop rein.
- **An update of a computer that runs rein as a service is undone** when the new version cannot start there.
- **Signing in a computer survives a dropped connection** while it waits for your approval.
- **A rein-connect relay picks up its sign-in provider's new keys** within an hour instead of after a restart.
- **The daemon encrypts and decrypts traffic with your other devices faster.** Since 2.6.0, released
  builds did this about 11 times slower than they should, measured on x86-64 Linux.
- **Back works on every phone screen.** Swipe from the left edge in the iPhone and iPad app. On Android,
  Back no longer reopens the screen you just left, leaves a pull request or issue for its list, and goes
  to the inbox instead of closing the app when an alert opened the thread. Screens that had no way back
  while they loaded or failed now have one.
- **The keyboard no longer covers what you type in.** On phones and tablets the app, its sheets and its
  dialogs end above the on-screen keyboard.
- **A subagent's own subagents no longer go missing.** One that started at the wrong moment could stay
  hidden under it, most often when it ran on another computer.
- **A workflow no longer loses a signal or your answer.** One that arrived just as the run was being
  read could start the step again, and the run then waited forever.
- **Windows: the first connection no longer holds up everything beside it.** Looking up the time zone
  can take seconds the first time after the computer starts. The daemon now does it while it starts and
  serves other work meanwhile.
- **Connecting and reconnecting wait less.** The daemon and relay send small replies without waiting for
  earlier ones to be acknowledged. The phone app reads its saved credentials together at start, and tries a
  new connection after 40 ms instead of 150 ms when one on the local network does not answer on wake. A
  network change while a connection is opening starts it again, and one that never opens is given up
  after 8 seconds.
- **A phone's inbox shows your unfinished new threads.** After Back or a restart, a draft was saved but
  nothing led to it unless you picked the same project again. They are listed under **Drafts** now.
- **Answers and queued messages.** A typed answer has a Send button on phones and computers.
  Confirming input with an IME keeps the draft. Editing a queued message shows which files it
  keeps, and phones can restore stashed text. An existing thread can hold files while offline.
- **Reconnecting.** Open files refresh after a lost session, Issues keeps its rows during brief
  outages, and interrupted image downloads can resume. Large file and attachment downloads
  now slow down as a paired device falls behind, leaving room for live output and replies.
  The iOS app also tells the client when the network changes.
- **Issue edits.** Reopening an issue on the same computer and account brings back unsaved
  fields and Jira comments after a reconnect. Restored fields wait for Save or Reset.
- **Long conversations.** Tool updates and rewinds avoid repeated scans. A streaming side chat
  follows the reply until you scroll away.
- **Agents.** ACP sessions check unexpected permission changes and retain commands during load.
  A quota refusal keeps the conversation. OpenCode checks its tools before an idle prompt,
  sends damaged images by path and limits retries without progress.
- **Subagents, skills, memory, MCP servers and pull request checks update by themselves again.** An app that
  was up to date ignored these changes, and a shared MCP call waiting for your approval, until something
  reloaded the list.
- **A memory you are editing keeps your text when it changes somewhere else.** The editor says that the note
  was changed or deleted, and asks before it saves over the other version.
- **An app that connects while rein starts no longer misses which agents are installed.** The list could
  arrive just before the answer it corrects, or be dropped while the app caught up on a long history, and
  the app then showed no agents until it reconnected.
- **A follow-up to a subagent on another computer survives a dropped connection.** Sent right after the
  link came back, it could end at once with the earlier run's error, and the other computer then refused
  to run it.
- **A prompt leaves the box only once its stash is stored.** With the browser's storage full, a stash was
  kept for the window alone and lost with it. Now the prompt stays in the box, with a notice (ADR-270).
- **A prompt whose start was refused never changes the one you are writing.** With a full stash it was added
  below your newer text. Now it always waits in the stash, whole: text, files, chips, permission mode and
  pull request. A notice says when storage is too full to keep it past closing rein (ADR-270).
- **Work on this PR, a refused start and a share never write over what another window saved in the same draft.** They go
  to its stash, and a notice asks you to reopen the draft (ADR-270).
- **Files you drop as paths into a new-thread draft are sent with it.** The box showed them, but the start
  left them out.
- **Removing an MCP secret that could not be saved says so, and trying again works.** On computers without a
  keychain, a failed write looked done until the next restart brought the value back.
- **Android's Back closes what is open first.** A sheet, dialog, menu, the terminal or a new-thread draft
  closes instead of leaving the thread or the app.
- **A closed GitHub draft shows as closed**, not as a draft.
- **Command output in a thread reads as it would in a terminal.** Colours show as colours, not codes, and
  a progress bar shows its last state instead of every step. Copy and find use the same plain text.
- **An agent hears when its typing or click did nothing** in a browser tab: a disabled or read-only
  field, a checkbox, or a list without that option, which it now sees listed. Rich text editors keep
  what an agent types.
- **Browser tabs on a Mac say they are Safari**, the engine they run on, so sites that refuse unnamed
  browsers may let you sign in.
- **One large or broken image no longer ruins a thread.** Images are fitted to what models accept, and
  one a model cannot read is given to the agent as a file. An Antigravity conversation that already
  holds a refused image continues in a fresh session with the thread's history.
- **SVG files can be attached.**
- **Approve never means "always".** With an ACP agent that lists its lasting option first, Approve
  could allow a tool for good. Approve and Deny now pick the one-time answer.
- **An ACP agent can no longer write outside the project through a link** in the project's folder.
- **Claude's own notices are shown,** such as a hook that blocked your message or a switch to another
  model. The thread then names the model that really answers.
- **ACP and Antigravity tools keep their output** when they finish, and no longer repeat it as JSON.
- Thumbnails of photos taken on their side are upright.
- **Uploads survive a dropped connection.** They go on from where they were, without Retry, and slow
  uplinks no longer time out. Files picked while the phone reconnects are kept.
- **A text reply can be sent while the computer is offline.** It waits and goes out later, as intended; the
  composer refused it.
- **Typed answers are not lost.** Words written for an agent's question or plan stay when you close the
  sheet, leave the thread or reload, and join your draft if the turn ends first.
- **An unsaved edit of a queued message opens again** after you visit another thread or reload. If the
  message is gone and you have a draft, or you press Edit on another message, the edit is stashed. Adding
  terminal output or a quote to the thread no longer replaces it.
- **What you type in a form stays until it is sent.** A pull request's title and description, a new
  branch's name, a new thread name, a side question or reply, and a review comment survive a closed dialog,
  another thread or file, a dropped connection and a failed request.
- **A dialog acts only on the thread it was opened for.** Git's push question, Open pull request, Link pull
  request, Rename, Switch harness and the phone's approval sheet could carry over to the next thread or
  approval. A commit, push and pull request you started goes on in its own thread, on its own computer,
  and asks there if it needs you.
- **A comment on its way outlives its page.** Leaving a pull request while a comment, reply or re-run is being
  sent no longer allows a second one, and words whose answer never came, for example because the app was
  closed, come back to the box. A dropped connection no longer replaces the page with an error.
- **MCP servers of two computers do not mix.** A late answer from one computer, or a dialog about its server,
  no longer reaches the other when you switch between them.
- **A double tap does not confirm.** Unsharing an MCP server and removing an SSH computer take their second
  press only after a short pause, like the merge button.
- **Text pasted from Word, Excel or Pages pastes as text,** not as a picture of it.
- **Dictation explains silence, and keeps what you said.** It says when nothing was heard or the
  microphone is muted, and keeps the screen on. When the microphone is muted partway, the words before
  that are transcribed. When it is unplugged or the connection drops, the recording is kept for Try again,
  up to the last word.
- **Find in thread marks matches in coloured code** and across bold or linked words.
- **Wide tables scroll** instead of breaking words into slivers.
- **The phone keyboard no longer capitalizes or corrects** commands, paths, names and searches.
- **A power cut or a typo no longer locks you out of a computer.** When a settings file was damaged
  (forge hosts, forge or Linear accounts, the Connect sign-in), rein's daemon never started again, and a
  damaged project list was emptied for good by the next project you added. rein now starts without the
  damaged file and keeps it beside the original, and saves can no longer be cut in half. If you go back
  a version, a list it can't read (projects, paired devices, the Connect sign-in, SSH and WSL computers,
  and others) comes back when you update again.
- **On Windows, a phone on your Wi-Fi can connect while a VPN or proxy is on.** Network access found one
  address at most, and turning it on dropped the Tailscale one.
- **Tailscale works when it starts after rein, and with the macOS app.** rein listened on the tailnet only
  if Tailscale was already up at start, and needed its command-line tool. It also no longer advertises a
  Tailscale address it isn't listening on.
- Pairing codes no longer fill up with container and VM addresses (Kubernetes, VirtualBox, LXD, Incus,
  Hyper-V and others), and a LAN bridge such as `br-lan` is no longer hidden.
- **The desktop app never uses, or signs in to, someone else's daemon.** When another account or a
  `reind` inside WSL held rein's port, "this computer" was refused, and the app sent it your access
  token. The app now checks that the daemon is yours before every connection, and starts yours on
  another port when the usual one is taken. `reind workflow` checks the same and finds that port.
- **Shortcuts follow your keyboard layout.** On AZERTY, Ctrl+A no longer quits rein; on Dvorak, paste
  no longer stops the agent. A shortcut you recorded on such a layout was saved by the key's place on a
  US keyboard: record it again in Settings → Shortcuts if it moved.
- **Agents find your tools after a slow login shell.** A shell that takes more than five seconds after a
  boot is asked again, and rein uses its last answer meanwhile. A terminal you opened in the meantime
  keeps running.
- **Replacing an old daemon no longer ends your terminals.** After a crash or an update, the app waited
  for turns before it replaced the daemon left running, but not for a dev server in a terminal. It now
  waits for terminals too, also for a daemon in WSL. Updating another computer now asks before it ends
  the terminals open there.
- **A steer that comes back after its turn ended starts the next turn** instead of waiting for you to send
  something else. One the agent may have read says **May have been delivered** and is not sent again.
- **Switches, ticks and the selected thread are visible in Windows contrast themes.**
- **Two windows no longer undo each other's collapsed folders and pane widths.**
- Searching Settings, files, models, skills and groups finds accented names typed without the accent.
- **A watch says when checks pass in a repository without required checks.** The agent waited for
  ever there, on Bitbucket, and with a token that cannot read branch rules.
- **Being offline no longer ends pull request watches.** About 16 minutes without a network removed
  all of them without a word. A watch that ends because the forge refuses access now says so.
- **The Pull requests page no longer uses threads of other projects.** It could hand a pull request
  to an agent in another repository, and push that thread's branch to the wrong remote.
- **"Review requested" no longer shows on every pull request.**
- **A failed read no longer brings back an old approval as new** on Bitbucket and Azure DevOps, and on
  Azure DevOps a second conversation started by the same person is no longer missed.
- **Requested changes no longer stay after the same reviewer approves**, on GitHub, Gitea and Forgejo.
- **A known merge conflict is not announced again each time the base branch moves.**
- **Gitea and Forgejo:** drafts no longer read as having conflicts, inline comments keep their own
  file, line and side, resolved ones show as resolved, and a failed read no longer brings back old
  comments as new.
- **A half-written pull request or issue comment stays** when you look at something else, and so does
  text you type while the last comment is being posted. Saving an
  issue's title no longer discards an unsaved description.
- **GitHub issue lists are no longer nearly empty** in repositories with many pull requests. When GitHub
  refuses the search they need, the list says so instead of looking complete.
- **A slow forge no longer holds back what it already answered.** Pull requests and issues open without
  reviewers, line counts or linked pull requests when those take more than 3 seconds.
- **Stop works while a message is still being prepared.** Pressing it while photos were made ready for an
  ACP agent such as Antigravity did nothing, and the agent did the whole job. The message is now not sent.
- **Files with conflict markers are no longer committed.** After a stash, squash or cherry-pick
  conflict, rein names the files still to resolve instead of committing `<<<<<<<` and pushing it.
- **A queued message survives an ACP agent that stops at its usage limit.** When the agent was gone
  before it got the message, the message now waits for the reset instead of failing.
- **A submodule or nested repository you choose is committed** when `diff.ignoreSubmodules` hides it.
  rein said there was nothing to commit.
- **A commit that a hook rejects leaves your staging as it was.** Hunks chosen with `git add -p`
  stay chosen and new files stay untracked. If the hook staged something itself or moved the branch, rein
  leaves the staging alone and says so.
- **A rejected commit keeps the message you wrote.** Edit message on the notice opens the panel
  again, and closing the panel no longer clears it.
- **A commit or push that went through is no longer reported as failed** when reading the status
  afterwards was slow or failed.
- **New worktrees work with `submodule.recurse=true`.** Threads in a new worktree could not start in
  a repository with submodules.
- **A branch that shares its name with a tag** can be committed, pushed and reviewed.
- **Branch review compares with `origin`** instead of the first remote by name, for a branch that
  tracks nothing yet.
- **Commit subjects and pull request titles no longer include signature checks** when
  `log.showSignature` is on.
- **An agent's edit no longer replaces what you are typing.** Text typed in an open file while rein
  read the agent's change was lost and could not be undone. Changed files also no longer jump in
  front of the tab you are reading.
- **Saving a file twice quickly no longer reports a conflict with your own save,** also when you leave the
  IDE and come back in between.
- **Save and close keeps the tab when the save did not go through.** After a conflict or a failed save the
  tab closed anyway and your last edit was gone. A file now also counts as unsaved until your computer
  confirms the save, also when you undo while a save is on its way, and resolving a conflict covers
  everything you typed.
- **Revert file in an agent's diff works for files that are not open.** It did nothing there, and said
  nothing when the file had changed. It now says why it left a file alone, and never undoes a save you make
  in the meantime.
- **Reload in the IDE keeps what you type while the file loads,** and your text stays when the file cannot
  be read. A slow answer no longer puts an older text back after a save.
- **A file or folder read for one workspace no longer lands in another** when you switch threads while
  it loads.
- **Project search no longer hangs on some non-English text.** Results also show the match when it is
  far along a long line, and spaces around the search text count.
- **A `~/…` link in a reply copies its path** instead of opening a broken page.
- **Search no longer finds messages you removed with Edit from here.**
- **A damaged thread history no longer makes rein restart forever.** rein stops, names the file and says
  what you can do. It never changes or moves the damaged file.
- **Codex turns on GPT-6 models show a cost.** New turns are priced; turns already recorded without a
  cost stay that way unless you set a price for the model.
- **Imported MCP servers arrive as you had them.** A server you had turned off, also in Claude Code's
  `/mcp`, stays off on this computer, WebSocket servers are no longer offered as HTTP, and tokens and
  headers your Codex, Claude Code or OpenCode settings take from environment variables come along. If a variable is not set,
  the server says which one. The import list shows all of this before you import, and names the
  WebSocket servers it leaves out. Import also finds servers Claude Code keeps for one project and settings
  moved with `CLAUDE_CONFIG_DIR` or `CODEX_HOME`.
- **OpenCode's questions reach you.** When OpenCode or one of its subagents asks a question, the
  thread shows a card you can answer or dismiss. Before, the thread stayed on Working until you
  stopped it.
- **A short provider retry no longer pauses a thread.** A 429 that OpenCode gets past by itself, or a
  Codex account reaching 100% on a turn that still finishes, no longer marks the thread as
  rate-limited or sends an extra "continue" later. An overloaded service or an empty balance no
  longer reads as a usage limit in OpenCode. A reset time that has already passed no longer resumes a
  Codex thread at once.
- **Codex says which files it wants to change.** The approval names them, on the phone and in
  notifications too, for its subagents as well.
- **Changing an OpenCode thread's permission mode reaches its subagents.** If a running one could not
  be given the stricter mode, rein tells you.
- **Images Codex generates appear in the thread**, with a step in the work log while they are made.
- **A subagent's uncommitted work is no longer deleted.** When a subagent in its own worktree finished
  or failed without committing, its files were removed with the worktree. The worktree now stays, and
  the result says where it is and on which branch, also with commits on no branch or an unfinished rebase
  or merge. A repository it cloned there keeps the worktree as well, also in a folder git ignores, until you
  remove it in **Settings → Worktrees**. Clean
  worktrees are still removed. Once a subagent has finished a turn, stopping it or a used-up budget no
  longer deletes its branch. While something the subagent started still runs, such as a dev server or a
  background agent, its worktree stays too, also after Stop. Another worktree you put in its place is never
  removed for it.
- **A new worktree rein could not finish setting up is only cleaned up when git finds nothing in it but what
  it put there.** A new or changed file, or a submodule that was cloned already, keeps it; a file git ignores
  does not. The error says where it is, and **Settings → Worktrees** lists it so you can remove it.
- **Remove anyway removes the worktree you were shown,** never another one that took its place while the
  dialog was open, and a subagent's branch only at the commit you saw. It now also works for a worktree with
  another repository or worktree inside, such as the clones Swift Package Manager and CMake make. A worktree
  that belongs to another repository is named instead, so you can remove it there first, and rein asks once
  more when it could not look through all of a folder. After this
  update, reload an app that is still open before you use it.
- **A worktree's record in git is not dropped while it holds a submodule's repository or a ref of its own,**
  whose commits may be nowhere else. A thread whose worktree folder you deleted by hand says so and how to go
  on.
- **Your `post-checkout` hook sees that a thread's worktree is new,** as after `git worktree add`: its first
  argument is all zeros. Hooks that install dependencies or copy `.env` only then now run for threads as well as
  for subagents.
- **A subagent whose worktree can't be set up leaves no branch behind.**
- **A worktree that is swapped for another folder while its checkout hook runs is never taken for the
  thread's.** The thread says so instead of working there.
- **"One thread, fresh session" tasks no longer end the last run's background work.** A slot that comes
  due while the thread still waits on a background agent or a build is skipped.
- **A scheduled task whose thread moved to another computer is paused with one failed run** instead of
  failing at every slot. The thread's pull request watches end too.
- **A failed workflow agent step says why**, such as an expired sign-in, instead of only pointing to its
  thread.
- **Pasting in the terminal with `Ctrl+V` no longer pastes twice.**
- **`Ctrl+C` stops a program again after you copy.** Copying clears the selection. On a Mac, `Ctrl+C` and
  `Ctrl+V` always go to the shell. Copying also works on a page served over plain HTTP.
- **Links in the terminal open in the desktop app.** `localhost` links open the server on the thread's
  computer.
- **Terminals can be scrolled on a phone**, and the `Ctrl` key works with letters, so you can press
  `Ctrl` then `C`. If rein can't read the clipboard, **Paste** says so.
- **Emoji no longer misalign prompts and full-screen programs** in the terminal.
- **Terminals on a distant computer keep up** with programs that redraw often, instead of falling
  seconds behind.
- **Closing a stuck terminal no longer holds up** your typing, messages and approvals.
- **An expired sign-in or a provider outage no longer uses up your queue.** After two turns in a row
  fail before the agent does anything, the rest of your messages stay under **Queue paused** until
  you press **Send now**.
- **Scheduled tasks and watched pull requests wait behind the messages you left on hold.** After a
  Stop with messages waiting, they used to start the thread again ahead of them.
- **The next message no longer hangs after a VPN change, a new network or a sleep.** rein ends an idle
  agent whose connection has died, and your next message resumes the conversation (macOS and Linux).
- **Undo on a second snooze brings the first one back** instead of waking the thread.
- **A damaged thread settings file no longer turns auto-settle back on.** rein keeps the settings it can
  still read, settles nothing on its own otherwise, and saves a copy of the file before replacing it.
- **A message to a thread whose worktree is gone says what is in the way** (the branch is checked out
  elsewhere or deleted, something else is at the path, a drive is missing) instead of "is not a
  directory on this host". rein never writes to a path that exists, never starts an agent in a folder that
  took the worktree's place, and never takes a branch from another checkout.
- **Several worktrees started at once in one repository no longer fail** with "failed to read
  …/commondir".
- **Computer faces sit in the middle of their ring.** In Settings, lopsided faces were drawn off to
  one side. All faces are also slightly smaller, so none crowds the ring.
- **Search no longer finds messages you edited away.** After **Edit from here**, the removed messages
  could still show up in thread search and in the results agents get.
- **A rein-connect relay holds many more computers.** It refused everyone's requests at roughly 18,000
  computers online, wrote two audit rows a minute for each, and took them all back within 1.5 seconds of a
  restart. It now spreads their return out when there are many, writes only what changed, and uses less
  memory for each connection. It also logs a warning when a proxy setting makes all clients share one rate
  limit. Update the relay and your computers to get all of it (ADR-290).
- **A rein-connect relay finishes a sign-in only in the app that started it.** The relay's own callback,
  `/v1/auth/<provider>/callback`, is gone. No rein app used it. If you run a relay, update it and take that
  address off your sign-in provider's list (ADR-291).

## 2.9.1 — 2026-12-25

### Fixed

- **Installing rein over SSH works on Debian, Ubuntu and other common Linux servers.** The build it
  copies to Intel and AMD servers could not start on them.

## 2.9.0 — 2026-12-25

### Added

- **Install rein on a server with your username and IP address.** In the desktop app, go to
  Settings → Hosts → Add host → Over SSH. Use your SSH key pair (recommended) or enter a
  password for this session. You can also specify a port, such as `192.0.2.10:2222`.

### Changed

- **Settings → Hosts & devices shows your computers as a live map.** Each computer shows its
  connection status. Dashed lines mark computers that are asleep or offline.
  Choose a computer or WSL distribution to see its details and open threads beside the map or, on a
  narrow screen, below it.
- **See what a theme does before you leave the page.** Settings → Appearance opens with a thread drawn
  in your current theme, so palette, terminal, math and title bar changes show at once.
- **See which computers are behind.** Settings → General lines up every computer by the rein version it
  runs, with Update all beside it.
- The Settings sidebar now uses text labels alone for navigation.
- **The iPhone app is built with the iOS 27 SDK.** It adopts the scene lifecycle that SDK requires.
  It still runs on iOS 16.2 and later.
- **Updated dependencies**, including Tauri 2.13, the Android libraries and the Rust and Bun
  toolchains.

### Fixed

- **A link that launches the iPhone app is no longer lost.** Opening a `rein://` link while the app
  was closed now reaches it (fixed in Tauri's window library).
- **Dialogs opened in Settings look right again.** On wide windows, some stretched to the width of
  the page and dimmed only part of the window, such as the one offering rein memory in place of
  Claude's.
- **The phone's Inbox badge appears only when something needs you.** It counts decisions, guest
  requests and approvals waiting for you, plus failures and lost connections you haven't opened.
  Finished threads you haven't read no longer add to it.

## 2.8.1 — 2026-12-23

### Added

- **Write instructions once for every agent.** In Settings → Instructions, set rules for all
  projects or just one, and see which instructions each agent receives. Project instructions
  take precedence. This works even when Memory is off.
- **Sync memory and instructions across trusted computers.** Turn on end-to-end encrypted sync
  in Settings → Labs to share notes, project records and instructions. You can keep individual
  notes on one computer and review conflicting edits before choosing which to keep.
- **Keep track of long conversations.** Use Compact now in the composer and see when a thread
  was compacted in the work log. Turn on Compaction checkpoints in Settings → Labs to carry
  requests, constraints, plans, files and unresolved errors into the next message and let the
  agent search earlier messages. Checkpoints and sync are both off by default.

### Changed

- **More control over what agents remember.** Review proposed notes and conflicts, undo a save,
  see which threads received a note and try a prompt to see which notes it would use. You can
  edit notes as Markdown, import or export them, and link or split projects. Memory stays off
  by default.
- **Enter adds a line on an on-screen keyboard.** Tap Send to submit. On desktop and phone,
  Stop takes Send's place while the agent works and the message box is empty. Typing a
  follow-up brings Send back.
- **Settings and narrow windows fit more on screen.** Computers and projects expand in place,
  and you can manage several moved-aside skills at once. The right panel, Issues, Usage,
  Welcome and pairing pages make better use of the available width.

### Fixed

- **CLIProxyAPI connection checks explain what failed** and suggest a fix. A rejected
  management key no longer triggers repeated background attempts that can lock you out,
  and checking the connection leaves the usage queue intact.
- **Installing rein in Debian under WSL** no longer fails with “Illegal option” when Windows
  line endings reach the installer.
- Confirming text with an input method such as a Japanese or Chinese keyboard no longer sends
  the message. An empty or whitespace-only message with no attachments is never sent.

## 2.8.0 — 2026-12-21

### Added

- **Another computer's pages keep their `localhost` address in the desktop browser.** On Windows,
  and on macOS 14 and later, a Browser tab of a thread on another computer now sends every
  `localhost` connection its page makes through the preview tunnel: the page itself, an API on
  another port, a WebSocket and an OAuth callback all reach that computer's servers, and the page
  keeps its own origin (and its cookies), even when the same port is busy on this computer. Only
  ports the thread lists are reached, never this computer's own servers or a name that merely
  points at loopback, and another user on this machine cannot use the connection. Each computer's
  pages keep their own cookies. Older Macs, WSL threads, the Preview tab and the phone keep the
  forward they used before (ADR-216).
- **A Stop, an approval or a thread action survives a dropped connection.** When the link drops
  just as you press Stop, Approve, Pin, Settle or Rename, rein asks again on the next connection
  instead of saying it failed. The computer takes each action once, so a resend never undoes a
  change made on another device meanwhile, a resent Stop never stops a newer turn or ends a wait,
  and a permission change is never sent twice. When rein can't tell whether it arrived, it says it
  may not have been sent, and the thread or the approval card updates by itself if it did
  (ADR-210).

- **The desktop app restarts this computer's daemon when it stops.** A daemon that crashes, runs
  out of memory or is stopped from Activity Monitor or Task Manager starts again on its own, backing
  off when it keeps failing, instead of leaving the app reconnecting until you quit and reopen
  rein. If its data was saved by a newer rein, the app says so and stops retrying (ADR-220).
- **Agents get your login shell's environment.** When rein is opened from the Dock, Finder or a
  launcher, or runs as a launchd service, agents now see the `PATH`, language, certificate bundle
  and SSH agent variables from your shell's startup files, so nvm or Homebrew tools, corporate CAs
  and an SSH agent your shell sets up (1Password, Secretive) work; on macOS the shell's agent takes
  the place of the system's default one. Nothing you set explicitly is replaced; set
  `REIN_NO_SHELL_ENV=1` to turn it off (ADR-220).
- **A window whose page crashed comes back by itself** on Windows, Linux and macOS, waiting longer
  and showing a short note if it keeps crashing (ADR-220).
- **WSL headless install across distributions and Use WSL only mode on Windows.** On a Windows
  desktop with WSL, Settings → Hosts (and the Welcome page) detect installed user distributions
  (skipping Docker, Rancher and Podman helper distros), offer one-click **Install rein in WSL**
  into every distribution with per-distro loopback ports (`47801`–`47899`), passwordless Connect
  sign-in (ADR-096), systemd service installation (or desktop supervision without systemd), and
  updates hooked into ADR-095. Turning on **Use WSL only** runs the chosen WSL distribution as this
  computer without starting the Windows `reind` sidecar, translates Windows drive and `\\wsl$` /
  `\\wsl.localhost` paths in folder pickers and drag-and-drop, and falls back to Windows with a
  plain notice if WSL or the distribution is unavailable. See [docs/wsl.md](docs/wsl.md) (ADR-179).
- **Settings for every computer at once, like T3 Code.** Settings pages for your computers start
  with "Settings for All computers". A setting every computer has (thread and auto-resume rules,
  the worktree branch prefix, memory, rein's tools per harness, the preview tunnel, the submodule
  default) is saved on every connected computer at once and reads Mixed where they differ. What
  each computer keeps for itself (harnesses, projects, scheduled tasks, secrets, forges,
  CLIProxyAPI, text generators, who writes thread titles and commit messages, worktrees) is listed
  in a section per computer. Pick one computer in
  the same menu to change only its settings without switching the computer the app uses; a computer
  that is offline, out of date, unreadable or refuses a change is named. The phone's Settings list
  has the same menu.
- **Move a thread to another computer** from its menu and continue with the conversation,
  local commits and uncommitted changes. Turn on [thread moves](docs/thread-move.md) in Labs
  on both computers first. rein checks that the other computer can run the harness
  before moving the thread.
- **Stop a dev server from the Servers list.** Each server in a thread's Preview tab has a quiet
  Stop button on devices paired with terminal access. The computer checks again that the thread
  started it, never touches the agent itself, and ends the server's process group, forcefully after
  3 seconds if it does not stop (ADR-203).

### Changed

- **Threads open with far fewer bytes over the relay and cellular.** A thread page, the thread
  list and a catch-up after a reconnect are now compressed inside the encrypted channel, and the
  relay carries data as compact binary instead of base64 text. Opening a long thread through
  rein-connect now moves about a fifth of the data it used to. Older apps, computers and
  relays keep working with newer ones; they just send the old way (ADR-211).
- **Long threads open fast, on every device.** Opening a thread you have not read on this device
  now loads its newest 20 turns first; older turns load as you scroll up, behind a quiet **Show
  earlier messages** line. Before, a new phone, a cleared browser or the web app read every event
  of the thread before showing the last message. The computer also stops keeping every streamed
  piece of a finished reply once its whole text is saved, so the journal grows about half as fast
  and older threads cost less to read. Find in thread, and a message search result, read older
  turns until the text turns up. An edit made on another device, a waiting subagent question or
  secret request, and a task that finishes many turns later all show correctly however far back
  you have scrolled. Computers that are not updated yet still send whole threads (ADR-229).

- **Typing and streaming cost the thread view less.** The thread view, its header and the
  composer are compiled by the React Compiler (annotation mode, ADR-215): a keystroke no longer
  redraws the model, effort and permission pickers, and a streamed token no longer redraws the
  whole composer. The startup bundle is unchanged. A coverage test fails when a compiled component
  breaks the Rules of React, CI checks that switching threads releases the views it left, and the
  build fails on a chunk import cycle.
- **Streaming replies cost a fraction of the main thread.** In a long agentic turn, a streamed token
  redraws only the reply it lands in, not every earlier reply and tool call, and the agent's state
  changes redraw only the running turn. The typing effect steps at most 30 times a second instead
  of on every display frame (120 a second on a ProMotion screen), and a big open block shows as it
  arrives. Splitting a reply into blocks resumes where it stopped, and the thinking orbs repaint
  together from one 24 fps clock. Long code blocks are highlighted in idle batches, and past 1,500
  lines or 200 KB stay plain. The look is unchanged.

- Reopening rein with a saved ticket now starts cleanly even if the previous connection
  is still open. When a computer's journal changes, old approval requests from a previous
  subscription no longer appear as new notifications.

- **Faster, more reliable computer connect, reconnect, and desktop startup.** Folded plain
  `Noise_IK` `Open`/`Welcome` into a single replay-safe RTT (with `x-rein-handshake` on native
  dials, `/secure?hs=<hex>` on browser/WASM dials, monotonic multipath resume, bounded first-flush
  replays, and full 2.7.0 fallback), wired production `Hello`/`Subscribe`/`ListThreads` pipelining
  into the app store, combined relay open authorization into one Postgres query with a bounded
  ordered audit writer and staggered relay-restart jitter, fixed half-open path outbound frame theft
  on the daemon, made local daemon harness detection non-blocking (with `harnesses_detecting`
  loading state) plus a direct desktop `Ready` signal and token file read, and hardened
  add-a-computer sign-in, approval, and SSH forward startup (ADR-178).
- **One row under the composer.** A thread's computer, harness, stats, context meter and branch now
  share one line under the composer instead of two. When the thread pane is narrow, the stats give
  way one at a time (time to first token first, the token total last), then the meter's label and
  the computer's name; hover, focus or tap the stats to see all of them. The phone's footer is one line
  too, with the context meter at its end.
- **The phone's reply box works like T3 Code mobile's.** In a thread it is one rounded box that
  stays a single row (attach, text, model, microphone, Send) until your text wraps, then puts the
  text on top with the controls under it. Send is always there; with an empty box while the agent
  works, the same button stops the turn. Hold Send to choose Queue or Steer, and type a space in
  an empty box to take the suggested prompt.
- **Memory lives in Settings.** Memory (Labs) no longer has a button in the sidebar footer or a tab
  on the phone. Open it from Settings → Memory → Open Memory, or ⌘K → Memory; the Settings
  sidebar stays beside it with Memory marked, and on a phone it opens from the Settings tab with a
  way back to Memory settings. Links from threads work as before.
- **Manage MCP servers in one list.** Add or import a server in Settings → MCP servers. Search
  by name when you have more than eight, then expand a row to see its tools, change which
  harnesses use it or share it with another computer. New servers open in the list, and
  shared servers show which computer runs them.
- **Change several skills at once.** In Settings → Skills, filter the list and select skills to
  enable, disable or remove together. On a phone, tap Select. If a change fails, the skill stays
  selected with a reason even if you left Skills while the change was running.
- **Full conversations can continue in a fresh session.** rein tries your request once more
  with recent history, including partial replies and command outcomes. After a handoff the agent
  can look up every missing range in the same thread. If an approval blocks recovery, rein
  asks you to answer or dismiss the request.

### Fixed

- **A big upload no longer freezes your computer's connection.** When a phone or another computer
  sent more than 4 MiB that arrived out of order (a direct path coming up mid-upload, or a path
  switch resending late), the daemon could get stuck handing it on and stop answering every remote
  device until a restart. It now hands the whole upload on in order. The app also confirms the last
  part of a large burst it received at once, instead of waiting for other traffic (ADR-211).
- **Streaming replies restyle less of the page.** The new-device notice card now takes its
  offsets from flags on the app root instead of a `:has()` selector, so each streamed block
  no longer makes the browser restyle dozens of unrelated elements.
- **An open Browser tab of another computer keeps working after the system takes its connection
  away.** When Windows or macOS closes the local listener a tab's `localhost` goes through, rein
  makes it again at once on the same port, for a person's tab and an agent's tab alike, so a
  reload or a link in the tab that is already open reaches the thread's servers again. Where the
  port is taken, the tab's page is opened again with a working route (ADR-216).
- **A resent action never runs twice, and a card being answered still shows on another device.** A
  Stop, approval or thread action still waiting on the agent is no longer forgotten when hundreds of
  others finish meanwhile, so its resend waits instead of running a second copy, and the app no
  longer resends one to a computer whose daemon restarted since. A device that opens a thread while
  another one is answering an older approval card now still sees the card, and can answer it if
  that answer could not be confirmed (ADR-210, ADR-229).
- **Phone alerts no longer go missing or out of order between relays.** A relay without Apple's
  credentials now leaves an iPhone's alert for one that has them, instead of dropping it; a
  database hiccup while saving an alert is retried rather than losing it; a finished agent's
  alert reaches Android before the next turn's Live Update even when that turn reached another
  relay first; a finish and the next turn's start that arrive together are both kept; a relay
  with push off still deletes expired alerts; and a late "token gone" answer no longer removes
  a phone that just registered again (ADR-218, ADR-219).
- **A file you attach again is never swept before you send it.** Re-attaching a file rein had
  already stored (one from a deleted thread, or a draft left more than a day) now gives it a fresh
  day before the cleanup may remove it, and the hourly cleanup rechecks, in the same step that
  deletes, that no message or send took the file meanwhile. Storing a file and removing it now
  take turns per file, so a cleanup that runs while the same file is being attached again can no
  longer leave its record without its bytes. Before, the send could fail with "attachment … does
  not exist".
- **One scheduled task stuck while starting no longer stops the others.** Each due run starts on
  its own, up to four at a time; a start still going after two minutes lets the next one start
  while it finishes. Slots a stuck start misses become at most one late run. A run waits for a
  place before it uses up its slot, so stopping the daemon while runs wait loses no once task, a
  run that is already starting gets two seconds to finish and record itself, and a task deleted or
  paused before its run starts starts nothing.
- **Large or hostile images can't stall the computer.** A thumbnail is made only for an image up
  to 12,000 pixels a side whose decode fits a budget worked out from the file's header and size
  before decoding: 192 MiB of pixels (a 48–50 MP phone photo fits) and 384 MiB in all, counting the
  compressed file and the decoder's working buffers, with two thumbnails at a time. The image
  itself is kept either way.
- **Committing a selection of thousands of files works**, on Windows too, where a command line
  holds at most 32,767 characters: a selection too long for the command line (commit message
  included) is handed to `git add` and `git commit` on their input, and the diff that describes it
  is read in batches and merged so each file counts once. On git older than 2.26 a long selection
  is staged in batches when nothing else is staged, and otherwise refused up front, naming the
  version.
- **Starting is faster for people who imported conversations.** Each start used to read every
  imported, forked or moved thread that never ran in full, only to find its newest message time;
  it now reads that one timestamp. Guest message checks read one row instead of the thread.
- **The usage ledger is cheap to open and report on.** Opening it no longer reads every usage
  row ever recorded, reports leave out each turn's raw provider answer, a subagent's token budget
  is summed in the database, and dated reports and reports for one thread or workspace seek their
  index instead of reading the whole ledger.
- **A burst of new threads writes at most three titles at a time.** Up to 16 more wait their
  turn, and threads past that keep their first-line title, so a fan-out of new threads no longer
  starts one title model process per thread.
- **Stop reaches an ACP agent that is waiting for your permission.** Pressing Stop (or closing the
  session) while an ACP agent such as Antigravity asks for permission now answers that request
  `cancelled` before cancelling, as the ACP spec asks, so the agent can stop instead of waiting for
  an answer that never comes. The permission card closes when you press Stop, and a request the
  agent sends while it stops is cancelled without a card. An Approve tapped at the same moment as
  Stop runs nothing and shows no error.
- **A stuck OpenCode server no longer holds a thread for two minutes.** Answering an approval or
  stopping a subagent now gives up after 10 seconds, like Stop, so the thread's Stop, approvals and
  messages stay usable. An approval answer whose reply timed out is shown as "may not have been
  sent" instead of failed, and its card closes once OpenCode confirms it.
- **Another user on the same Linux machine can no longer use your preview forward through IPv6.**
  A program that connected to a forward's port with an IPv6 socket was let in without its owner
  being checked. Now every desktop finds the owner of such a connection, and refuses one it cannot
  find, so programs like PowerShell 7 and Java that use those sockets work on Windows and macOS too
  (ADR-216).
- **Slow checkouts, submodules and commit hooks finish, and removing a worktree never loses half of
  it.** A new worktree's checkout (the project's post-checkout hook, Git LFS) and submodule update,
  and a commit's hooks, are no longer cut off after two or three minutes; only a 30-minute guard
  remains, and a daemon that stops cancels a create still running its hook and rolls it back.
  Removing a worktree from Settings now moves the whole checkout aside first and deletes it in the
  background, so a file open in another program, a read-only folder or a running dev server either
  stops the removal with nothing touched or doesn't matter, instead of leaving a half-deleted
  checkout whose ignored files are gone. rein first proves the folder is that worktree's checkout,
  records and locks it while it is away, refuses a checkout a program still works in, and keeps
  anything written into it after its last check instead of deleting it. A commit's staging, hooks
  and retries share one 30-minute budget the app waits out, and a hook that leaves a process
  running no longer makes a commit that landed look failed. Settings keeps a long clear running
  until the daemon has finished instead of offering a retry too early (ADR-208).
- **A Codex turn that hits "model at capacity" tries again by itself.** When Codex ends a turn
  because the selected model is overloaded, rein keeps the turn going and asks Codex to continue
  the same conversation after a short wait (2, 4, 8, 16, then 30 seconds, five tries at most),
  showing **Retrying (1/5)** meanwhile. Your message is not sent again, a steer sent during the
  wait reaches the retried turn (or goes back to the front of the queue if the turn ends first),
  and Stop ends the wait at once. Only after the fifth try fails does the turn fail, with Codex's
  own words (ADR-212).

- **Looking at Changes no longer makes an agent's `git commit` fail.** Opening the Git status, the
  commit message or the review pane while an agent staged or committed could make the agent's git
  fail with "Another git process seems to be running": git's own `git diff` saves its file checks
  to the index under its lock. rein now reads through a private copy of the index and replaces the
  real one only for an instant when no other git holds the lock. New worktrees refresh their index
  once, so later reads stop re-reading every file, and rein's own git never starts Git's automatic
  garbage collection in your repository; what rein fetches is repacked now and then instead, unless
  you turned automatic gc off or the repository keeps a multi-pack-index. The reads run no
  repository hooks and follow your `diff.renames` and `diff.ignoreSubmodules` settings (ADR-207).
- **Updates of rein and of agent tools finish safely.** A brief GitHub error no longer fails
  `reind update` or an update started from another device: rein retries it up to three times and
  resumes a broken or very slow download where it left off. An agent-tool update that takes longer
  than 15 minutes is no longer killed partway, which could leave the tool missing; Homebrew
  downloads now give up on their own when the network stops. While Claude Code, Codex or OpenCode
  is being updated, a new turn on that tool waits for the update to finish, and says so quietly in
  your language, instead of starting a half-installed program; a thread that is just starting
  holds an update off until its program is running. The app follows a slow update for as long as
  rein lets it run (up to 2 hours) instead of giving up after 17 minutes (ADR-227).
- **Full-screen programs keep working when you open a terminal on another device or it catches
  up.** Opening a running terminal, or a resync after falling behind, now restores the alternate
  screen (so the shell's scrollback survives vim, htop, less or an agent CLI and returns when it
  exits), mouse and wheel input, application arrow keys and keypad, bracketed paste, focus
  reports, the scroll region, wrap/origin/insert modes, the cursor's shape, the title, the current
  colours and a line waiting to wrap. Output cut off in the middle of an escape sequence or a
  UTF-8 character continues correctly instead of printing as stray text, and a synchronized
  update in progress is no longer missing from the screen. A taller device gets the cursor on the
  shell's line, leaving a full-screen program restores the shell's colours, and a question the
  program asked the terminal that the screen cut in half is answered once. Scrollback is now also
  bounded by memory (its lines take about 16 MiB per terminal, plus room the terminal library
  reserves as it grows), so a very wide terminal keeps fewer than 5,000 lines (ADR-197).
- **A slow agent CLI is no longer reported as "not installed".** When Claude Code, Codex, OpenCode
  or Antigravity takes too long to report its version as a thread starts (the first run after an
  update while antivirus scans it, a busy computer, a version manager on a slow disk), rein gives
  it up to 30 seconds; if that copy is still slow, rein starts the copy it found before (with
  version-dependent extras off after an update), never another copy that failed. If it still cannot
  tell, the thread says the CLI is slow and to try again, not that it is missing.
- **One computer on a newer rein no longer hides every computer's account limits.** A harness,
  state or window kind this rein does not know yet is left out on its own, and the rest of that
  computer's limits, and every other computer's, still show. The same holds for the computer list.
- **One failed limits read no longer blanks an account's bars.** The last good reading stays,
  marked "Couldn't read just now", until the retry answers; a second failure in a row shows the
  error. Other computers see it as stale too, never as a fresh reading.
- **A failed dictation keeps your recording.** When the host cannot transcribe for a reason that
  may pass (including the connection dropping mid-upload), the note offers **Try again**, which
  sends the same recording again, and for ten minutes the microphone does the same; a rejected key
  or missing settings still points at Settings → Voice.
- **Browser tabs for agents stay within the four-tab limit** when an agent opens several at once,
  and a call cancelled by Stop no longer leaves a waiting entry behind.
- **An ACP agent command like `~/.local/bin/agent` is found** in your home folder instead of
  showing as unavailable, and Settings now accepts it.
- **Phone alerts arrive once, survive a push-provider blip, and an answered approval stops
  buzzing.** Connect now sends to all of an account's phones at the same time, so one phone whose
  route to Apple or Google hangs no longer delays the others by up to a minute, and a request that
  timed out is never sent again (it could have shown twice). An alert Apple or Google turned away
  for now (a 429, a 5xx, a connection that never opened) waits, encrypted, in Connect's database
  and is tried again with backoff and the provider's `Retry-After` for up to 10 minutes, across
  relay restarts, instead of being lost after a third of a second. An approval or question answered
  on another device before its alert left is no longer sent, and an iPhone's alert for a thread is
  replaced by that thread's next alert instead of stacking. A phone token APNs or FCM keeps refusing
  for this app gets no more alerts after three refusals over a day, and is deleted (ADR-219). Each
  phone now gets its alerts one at a time and in order, even across several relays, so an older
  alert can no longer land after a newer one; an iPhone keeps a finish that is waiting when the
  next turn starts, and Android gets that finish before the next turn's update; a waiting alert is
  not sent to a phone removed meanwhile or for a computer switched off meanwhile; a finish is never
  sent past the completion cutoff; and a sign-in alert is not sent again once its code is no longer
  the one waiting.
- **MCP servers, sync state, usage and workflow runs no longer go missing after a database
  change.** When a table gained a column on one connection (a fresh `mcp.db`, or the first start
  after an upgrade), a read on another connection could crash SQLite's worker thread and return
  nothing, with no error, so a shared or synced MCP server looked absent. Reads now name their
  columns, and a new `mcp.db` is created in its final shape.
- **Computers added over SSH connect over slow links and clean up after themselves.** A computer
  about a second of round trip away now connects: SSH's own sign-in no longer counts against the
  time reind has to answer, and each check through the tunnel gets seconds, not two, and never
  more than its budget. Waking this computer from sleep now checks every tunnel within a few
  seconds, even one that shows as connected: one that still answers is kept instead of replaced
  (and dropping the app's connection), and one that doesn't is dialed again within about 40
  seconds. Every SSH call sends keep-alives, so an install over a link that died fails in about a
  minute rather than ten (a call through your own `ControlMaster` connection follows that
  connection's keep-alive settings). A timed-out or failed call or a closed tunnel also ends its
  `ProxyCommand` helper instead of leaving it running (or hanging the call); on Windows each `ssh`
  runs in a job object that ends with it. rein no longer starts a shared SSH connection of its
  own, so ending its calls never closes yours. Two adds of one computer at once no longer spoil
  each other's upload; a failed upload deletes its copy, and the next add to that computer clears
  rein's own copies left there more than a day ago, never a file of yours.
- **Forge tokens stay on the forge's own host.** A self-hosted GitLab that redirects to another
  host no longer receives the `PRIVATE-TOKEN` there, a GitHub or GitLab list whose next page points
  at another host stops with an error, and no request ever carries an account's token to a host
  other than its forge.
- **Background PR polls no longer spend your rate limit.** GitHub's REST, GraphQL and search
  limits are counted apart; watches and the checks poller stop while a tenth of the quota is left
  and never make your own clicks wait. A corporate proxy's 403 is no longer mistaken for a rate
  limit.
- **Importing a token from `gh` or `glab` works for GitHub Enterprise and self-hosted GitLab**, no
  longer hangs on a locked keyring (it stops after 15 seconds), and an expired glab login is
  refreshed from glab on its own. The CLI is always pinned to the account's https host, a refreshed
  token must belong to the same user, nothing a CLI prints reaches an error, and a glab OAuth login
  now works with GitLab.
- **Opening a pull request after a timeout finds the one already opened** (drafts included)
  instead of failing with "already exists", and never takes a fork's PR from a branch of the same
  name.
- **Each PR poll costs less**: list reads are revalidated, the PR and its reviews are read once,
  and a missing branch-protection rule is remembered. Bitbucket and Gitea read a PR's diff once
  for all its pages and list a too-large one by file; Gitea lists no longer stop early on servers
  that cap the page size.
- **Commit-message text skips huge files**, naming a large lockfile or dump instead of reading it
  and keeping only what it needs of a one-line minified file, and a thread's linked issues load
  together.
- **Desktop updates are found within the hour, even after the laptop slept.** The app checks
  hourly by the wall clock instead of every four awake hours, tries a failed check again two
  minutes later, and a check that fails (no Wi-Fi yet after waking) no longer takes away an update
  it already offered.
- **A downloaded update waits on disk, not in memory.** The app streams the download to its cache
  folder and reads it back only to install, instead of holding tens of MB for as long as you put
  off restarting; one cleared by the OS downloads again before installing.
- **Installing an update on Windows no longer leaves SSH forwards or WSL daemons running.** They
  stop before the installer starts (it ends the app without its usual exit) and come back if it
  does not start.
- **Opening rein while the Windows installer is still running no longer says the update did not
  apply** or starts the old daemon in the middle of the install: that launch leaves the installer
  alone, and one that cannot tell starts nothing and looks again for up to five minutes after the
  install began before saying so. A download that turns out cut short or corrupt is fetched again
  before anything stops, and a failed download stops nothing.
- **reind's logs no longer grow without limit.** A macOS launch agent and a background daemon an
  SSH add started now write their own `reind.log`, capped at 10 MB with two older files
  (`reind serve --log-file`, `REIN_LOG_FILE`). The desktop log keeps its older file when another
  program holds the log open, copying it aside instead, and no longer retries the rotation on
  every line. A launch agent from an earlier release switches over once you run
  `reind service install`; agents and terminals don't inherit the log's location.
- **A computer whose clock is off no longer confuses the app.** Each daemon now says its clock
  in its hello, and the app compares that computer's times on it: a thread's age in the sidebar,
  and whether a message is still about to start its turn (when Snooze is unavailable). A WSL or VM
  clock that lagged after its host slept, or a phone a few minutes off, used to show "now" for an
  older thread and offer a Snooze the daemon then refused. When the computer's clock catches up,
  the next turn it starts corrects it. An older daemon says nothing, and its times are compared on
  this device's clock as before.
- **Saving a setting on All computers no longer waits on one that is asleep or reconnecting.** A
  computer that is often offline and not connected is named as not reached at once; one that is
  reconnecting gets three seconds, as does one whose connection drops while it is being read,
  instead of holding the "saved" answer for 10 to 20 seconds. The others keep the change, as
  before.
- **The MCP server editor never brings back, overwrites or copies a server.** Saving an editor
  opened before the server was removed elsewhere no longer recreates it, **Add** with a name that
  is already used no longer replaces that server's command and credentials, a rename no longer
  leaves the old server behind (or overwrites one with the new name), and a harness or computer
  switch flipped elsewhere is no longer switched back by a save. The editor says when the server
  is gone or changed and offers **Reload**. Older daemons keep the old save, checked against a
  fresh list first. See [docs/mcp.md](docs/mcp.md).
- **A `?daemon=` / `?token=` link no longer chooses a browser tab's daemon behind your back.** In
  a browser tab running rein's UI outside the apps (`vite dev` or `vite preview`, a self-hosted
  copy), a link
  with `?daemon=` and `?token=` used to replace your saved token and dial the link's daemon in
  plain text, and kept doing so on every reload, so a crafted link could send your prompts to
  someone else's computer. Now both values leave the address bar at once and nothing is saved:
  Add a computer asks first, naming the daemon's full address and warning when it is unencrypted
  `ws://` off this computer, and only **Connect** saves it. A link that changes nothing asks
  nothing, your saved token is never sent to another daemon (and stays saved for the daemon on
  this computer), and a link that names a value twice or an address with a user name or `#` in it
  is refused. If the tab uses a directly paired computer or one on your rein-connect account, the
  card names it and says that **Connect** replaces it, and it does. The desktop and phone apps' own start-up
  address keeps working with no prompt (ADR-230).
- **A browser link with `?pair=` no longer pairs by itself.** Opening the page your computer
  serves, or the web app at `/app/`, with a `?pair=` link used to store that pairing and connect to
  it. Any web page could link there with a pairing for its own computer. Now it opens Add a
  computer with the same card as a tapped link on the phone, naming the computer and its address,
  and nothing changes until you choose **Connect**. A link that isn't a complete pairing link
  shows no card, and the app says why (ADR-230). A pairing link pasted without encoding no longer
  leaves its one-time secret in the address bar or browser history.
- **A pairing link is offered again if the phone app was killed before you answered.** Opening
  the same link again used to do nothing, because the app treated it as handled. It now counts as
  handled only once you answer its card (ADR-230).
- **A reply with thousands of `]` no longer freezes the app.** The Markdown parser looked back over
  the whole reply for each `]`, so 32,000 of them took over 13 seconds and froze the thread each
  time it opened; it is patched to parse them in linear time. While a reply is still being
  written, a very long or bracket-heavy last block shows as text, its code in code wells, until it
  finishes. A finished turn's change card no longer fetches its diff again each time
  the agent's state changes.
- **A turn that finishes while its window is hidden stays unread.** The open thread (or side chat)
  was marked read on every device even when its window was minimised, behind another app, in a
  background browser tab or on a phone that was put away, so the Unread dot never showed. It is now
  marked read only while the window is shown and focused, and the moment you come back to it.
- **A failed load of the connection module no longer blocks every later connect.** If the web app
  or a phone lost the network while loading it, every connect after that failed until the page was
  reloaded; the next connect now loads it again.
- **A subagent's result reaches its parent agent even after the parent stopped waiting.** When a
  child finishes while its parent thread is idle, rein sends the parent one message with the
  result, which starts its next turn, as T3 Code does; a result the parent already read is not
  sent again. After you press Stop on the parent, children that finish don't wake it until you
  write to it again (a new message, or Send now or Steer on a queued one); those results are not
  sent later. The parent's turn keeps the permission
  limit of the agent that started the child (ADR-225).
- **Updating rein no longer fails running subagents.** A daemon restart continues a running
  subagent's child like any other thread, and the subagent finishes normally (ADR-225).
- **OpenCode parents no longer time out waiting for a subagent.** `get_subagent_result` answers
  within 45 seconds ("still running" when the child is slow), and a long result comes in pages.
- **A scheduled task fires on time after the computer sleeps.** A slot that came due during sleep
  runs within a minute of waking instead of hours later, and a clock that steps back (WSL after the
  host sleeps) never runs a slot twice.
- **A workflow agent step's time limit holds across restarts** instead of starting over each time.
- **A turn whose agent goes silent ends instead of running forever.** When Claude Code, Codex,
  OpenCode or an ACP agent stops answering in the middle of a turn (a gateway that holds the
  request open, a retry that never comes back, an Antigravity prompt left unanswered), rein stops
  the turn after 15 minutes of silence and marks it failed with a plain reason, so the next queued
  message runs and a parent thread, scheduled task or workflow waiting on it hears that it failed.
  Time a tool runs, an approval waits, a subagent works or the model thinks (even when its thinking
  is hidden) never counts, and neither does a computer that was asleep. While a provider retries a
  failed request by itself the turn says **Retrying (2/10)** instead of failing; tap it to read the
  provider's words. Set `REIN_TURN_STALL_MINUTES` to change the wait, or `0` to turn it off
  (ADR-201).
- **A turn whose new agent session ends it before rein writes the prompt now ends instead of
  staying Working.** rein claims a turn's prompt and then writes it. A session started for that
  turn that reported usage, a limit and the turn's end in between had its end and usage dropped as
  an earlier turn's late output while the limit was applied, so the thread kept spinning. This
  covers a person's Send and a queued message that starts on a fresh session. The test agent
  triggers it; no shipping agent is known to report before its first prompt, so this is a
  robustness fix in the daemon.
- **rein's databases stay small and survive a power cut on a Mac.** Every database rein keeps
  (threads, attachments, worktrees, subagents, skills, usage, memory, workflows, MCP servers) now
  shrinks its write-ahead log back to 128 MB after a burst instead of keeping its peak size for
  weeks, syncs checkpoints to the drive itself on macOS (`checkpoint_fullfsync`), so a dead battery
  can no longer corrupt a database, no longer waits for the disk on every commit, and keeps query
  statistics up to date (on open and every six hours).
- **Attachments load without reading whole files.** Checking that an attachment still exists, or
  loading part of one, reads only those bytes, on a background thread, instead of reading up to
  50 MB on the daemon's async workers; committing an upload hashes it in pieces and never writes a
  half-copied file.
- **Workspace search stops when you are done with it.** Running a new search, closing the search
  panel or leaving the IDE stops the old one at the next file, files over 8 MB (minified bundles, logs) are skipped, and a
  file stops being read once the result cap is reached, so one huge file can't fill memory.
- **File changes arrive in batches and are never silently lost.** A watched workspace now sends
  about 100 ms of changes in one event with each file once, instead of one message per change, so
  a branch switch or a build no longer floods the phone or the relay; when changes were lost in a
  burst, open files are re-read. On Linux, folders the repository ignores (`dist/`, `.venv/`,
  `build/`) are no longer watched, and setting up a large workspace's watch no longer holds up
  other watches (ADR-209).
- **A busy computer no longer looks disconnected.** While a computer was answering a slow request (a
  forge call, a long search), the app's connection check waited behind it and could drop a healthy
  connection and reconnect. The computer now answers that check straight away, ahead of other work.
- **A reloaded thread list never shows an older state.** A thread that finished while the list was
  on its way could show Working until it changed again. The list now keeps anything newer the app
  already has, and threads that did not change keep what is on screen, so a reconnect no longer
  redraws every row. A list that arrives just after you switch computers now stays with the
  computer it came from instead of showing on the one you switched to.
- **A laptop is reachable again within seconds of waking.** After sleep, the computer's link to
  rein-connect could look connected for up to 30 seconds while phones saw it offline. It now checks
  the link as soon as it wakes and reconnects at once if the link does not answer.
- **Changing a Claude thread's effort no longer kills its background agents.** The new effort is
  applied to the running Claude process, as a model change already was. When a change still needs a
  new session (clearing the effort, or a Claude Code that does not take it in place) while the
  thread is Waiting on a background agent or wake-up, rein keeps the session and asks you to wait
  for the work or press Stop before your next message, instead of silently ending it (ADR-228).
- **A usage limit that arrives after you press Stop no longer resumes the thread at the reset.** The
  limit is still shown, and Resume at reset is still there to press (ADR-228).
- **Claude `/loop` and `CronCreate` jobs keep running in an idle thread.** rein no longer ends an
  idle or settled thread's Claude session while it keeps a scheduled job. The hold lasts up to 24
  hours after the newest job; a loop that fires more often keeps the session alive through its own
  runs, until Claude expires the job. rein says in the thread when a session that kept jobs ends
  (ADR-228).
- **Previews no longer drop the connection, keep their localhost address, and WSL pages reach the
  right server.** A page loading through the preview tunnel now waits behind thread events instead
  of in front of them, and several pages loading at once no longer drop the connection (which
  reloaded every preview). A forwarded page opens at `localhost` on the server's own port when
  nothing on this device uses it, and keeps the same port while the app stays open, so its
  cookies, storage and OAuth callbacks keep working. A WSL distro's dev servers go through the
  tunnel, so a Windows server on the same port no longer answers in their place. A forward recovers
  when the phone or the OS takes its listener away, the phone moves page bytes as base64 instead of
  long number lists, and the scanner slows to every 30 s while the app's window is hidden. On Linux,
  another user's process can no longer reach a forwarded server, and an agent browser tab that
  finished opening after its call timed out now closes (ADR-205).
- **Saving a memory no longer fails with "database is locked" right after another save was
  refused.** A memory write that was turned down after it had started writing (for example
  because its reason contained a credential) let go of the database a moment late, and a write
  that came straight after could fail instead of waiting. Memory writes now take the database's
  write lock when they start, so they wait their turn, also when another program such as a backup
  has `memory.db` open.
- **A thread whose saved agent conversation is gone keeps working.** When Claude Code, Codex,
  Antigravity or OpenCode no longer has the conversation a thread was resuming (cleaned-up
  transcripts, a changed config folder, an agy update, a deleted session), rein continues the same
  message in a fresh session with the thread's history and says so in a quiet line, instead of
  failing that message and every later one. A Claude transcript that was cut off before it saved a
  message, and a Codex thread archived outside rein, are recovered too, and a Codex thread whose
  saved history Codex rejects (`invalid_encrypted_content`) starts fresh on the next message. See
  [docs/provider-switch.md](docs/provider-switch.md#when-the-saved-conversation-is-gone) (ADR-200).
- **A big paste into a busy terminal no longer freezes the connection.** Terminal input now waits
  in a queue per terminal, so a program that is not reading (a running install, a hung command) can
  no longer stall every thread and terminal on that connection. Past 1 MiB of waiting input, more
  is refused until the program catches up. Terminals also start clean: they no longer inherit the
  tmux, screen or zellij session `reind` was started from, or rein's pairing secret (agents don't
  either), and an AppImage install no longer leaks its bundled libraries into agents and
  terminals. fish no longer waits 10 seconds at startup, a shell that exits while a background job
  is still running reports its exit right away, macOS terminals start bash and zsh as login shells
  with a UTF-8 locale, Windows PowerShell and Command Prompt use UTF-8, and quitting rein closes all
  terminals at once. See [docs/terminal.md](docs/terminal.md) (ADR-206).
- **The phone survives running short of memory.** On Android, a WebView renderer the system kills
  for memory (or that crashes) restarts the app instead of crashing it; when the system says it is
  short of memory, on Android or iOS, the app lets go of kept threads it can read again and of
  cached code highlighting. Kept threads also have a size budget (24 MB on the phone), not only a
  count, so a few very long agent threads can no longer fill the WebView.
- **Interface updates reach the phone sooner and are no longer lost to one bad start.** A
  downloaded interface whose start was cut short (the system reclaiming memory, the app swiped
  away) falls back for that start and is tried once more after ten minutes; only a second failed
  start blocks it, and a start that never loaded it does not count. A staged update now also
  applies when you come back to the app after five minutes away, unless you are typing, uploading,
  signing in or arriving through a link or an alert, instead of waiting for a cold start. A
  glance of a few seconds before the system closes the app in the background is not a failed start.
- **On iOS, a few seconds in another app no longer drops the connection** (pending a device check):
  leaving the app starts a short background task, and a short trip only checks the connection
  instead of replacing it.
- **Credentials stay on their own server, and opening a project never runs its commands.** An MCP
  server's configured headers (an API key, a bearer token) are no longer sent to another host when
  the server redirects, and a legacy SSE server that names a message endpoint on another host is
  refused with a clear error instead of receiving them. Opening a folder whose `.git/config` sets
  `core.fsmonitor` no longer runs that command from any of rein's git reads (file badges, the Git
  panel's status, commit messages, the review pane). Preview and MCP App pages carry their sandbox
  in the page itself, and the desktop window refuses to navigate away from the app and replaces
  any other top-level page that loads. An operator's `REIN_PAIRING_PSK` is removed from the
  daemon's environment at startup, so agents, terminals and dev servers no longer inherit it
  (ADR-231).
- **Antigravity shows why it failed instead of hiding it.** A signed-out, out-of-quota, timed-out or
  crashed `agy acp` start now shows agy's own error instead of quietly switching to the older
  stream-json mode, which failed the same way a launch later and ran approval threads in plan mode.
  That mode is now used only for an agy without ACP, and the thread says so and what is missing. A
  stray log line on agy's output no longer marks a good turn failed, and a turn that ends with no
  reply at all (how agy reports a mid-turn network drop) is a retryable failure, not an empty
  "completed" turn. See [docs/acp.md](docs/acp.md#antigravity-failures).
- **Phone alerts open the right computer's thread, and coming back to the app is cheaper.** With
  more than one computer, tapping an alert from a computer that wasn't in front asked the wrong
  one and showed an error or an empty thread. Alerts now name their computer and open the thread
  there; on a cold start the tap waits for that computer, and one this phone never connects to
  says "This thread isn't on this device". On Android, a short trip to the photo picker, a
  permission dialog or the sign-in browser only checks the connection instead of re-dialing every
  computer, and once the app has been put away for 30 s it stops probing, folding and saving at
  full rate (alerts still arrive). Reopening the app from Recents after Android closed it opens
  home, not the last alert's thread, and a lifted Data Saver or Doze block reconnects at once. The
  phone re-registers for alerts only when its token, app version or account changed, and removes
  itself from Connect when notifications are turned off in the OS settings. See
  [docs/mobile.md](docs/mobile.md) and [docs/mobile-notifications.md](docs/mobile-notifications.md).
- **A dev server you are previewing no longer dies ten minutes into a review.** Ending an idle
  agent session ended everything its agent started, so `npm run dev &` went down while the page was
  open. The idle session now stays while a server its agent started is listening (up to a day), and
  ends once the server stops. Settling or archiving the thread still ends everything (ADR-203).
- **`npm run dev &`, `nohup` and `setsid` servers show up in Servers and open on other devices.**
  A server whose starting shell exited was reparented away from the agent, so it was not listed and
  the preview tunnel refused it. rein now also counts what is still in the agent's workload (its
  cgroup or Windows job, the processes seen in its tree, its process group, or its launch marker on
  macOS and Linux without cgroups) (ADR-203).
- **Servers no longer lists the agent's own MCP servers or automation browsers.** A headless
  browser's DevTools port and an MCP server the agent CLI started itself are left out (ADR-203).
- **OpenCode turns survive a dropped event stream and no longer end early.** When OpenCode's event
  stream drops, rein reconnects quietly instead of marking the turn failed. It then catches up with
  what it missed: a turn that finished during the gap ends completed, failed or stopped, as OpenCode
  recorded it, with its reply. Permission questions asked during the gap appear, and ones OpenCode
  dropped are removed. Subagents catch up the same way. A stuck stream (no answer in 10 s, or no
  heartbeat for 45 s) is reopened. A failed step or compaction that OpenCode retries no longer ends
  the turn, and a Stop no longer shows as a failure. A prompt that never reached OpenCode is reported
  as not sent, so it goes back in the queue. Threads that start together no longer fail on OpenCode's
  "database is locked". Long model lists are no longer cut off at 64 KB, so no models go missing and
  the default is marked again. See [docs/opencode.md](docs/opencode.md) (ADR-198).
- **Revert in Changes checks the selected turn and computer, and only offers what it can undo.**
  Even in the HEAD view, Revert puts back the state from before the selected turn.
  - Modified files: it restores a file the turn changed when rein holds a copy from before the
    turn. That is the case when the agent's tools first looked at the file before anything in the
    turn had changed it. It writes back exactly the text the diff shows, and only while the file
    still matches the list.
  - Files the turn created: Revert deletes them only when a checkpoint proves they didn't exist
    before. That needs Labs › Rewind files with Edit from here, in a rein worktree.
  - Everything else: for a file a shell command changed before any tool looked at it, a new file
    without that checkpoint, or a computer that needs an update, the file's Revert button is off
    and says why. Revert all counts and changes only the files that qualify, and is off when none
    do.
  - It refuses linked paths (OneDrive and other cloud placeholders on Windows aren't links), files
    changed after review, and a path that has reappeared since the list loaded.
  - Confirmation warns that later edits already in the list will be lost. Diffs load a few at a
    time while the view is open (ADR-222).
- **One part failing to draw no longer blanks the whole app.** The sidebar, the right panel, the
  main view, dialogs, banners and the phone's panel sheet each recover on their own with Try
  again, and anything else shows Try again, Reload and Copy details instead of an empty window.
  One message block that fails to draw shows as its text instead of taking the thread down. If
  the code for math, a question's answer fields or a plan cannot be fetched, they show plain text
  and fields (with each choice and a Send button), so a pending question can still be answered;
  the phone's approval sheet falls back to a plain answer form too. A subagent's hover card or an
  MCP App that cannot load leaves the thread drawing. A file named like `x.__proto__` no
  longer crashes the editor. On the phone, a downloaded interface counts as working only after a
  few seconds without such an error, so a broken one rolls back on the next start.
- **A PR's checks never read as passed while CI is still running.** A check read that fails or
  is rate limited part-way now fails as a whole instead of showing what was left (often one green
  deploy status), so a PR watch no longer tells the agent "the required checks passed" early or
  repeats an old failure. Required checks that have not started yet are listed as "required, not
  reported yet" and keep the PR pending. Gitea and Forgejo checks count only each status's newest
  result and match required-check patterns the way Gitea does, a cancelled GitHub run that a newer
  run replaced no longer fails the PR, GitLab jobs that are allowed to fail (and manual deploy
  jobs) no longer fail it or keep it pending forever. A GitLab cancellation wakes the agent once
  cleanup finishes. Incomplete GitHub review-thread reads show an error so resolved threads stay
  resolved. See [docs/forges.md](docs/forges.md).
- **Claude Code threads show what they cost.** Claude Code reports a running total for its
  process (and, from 2.1.280, for a resumed session), and rein added it up turn after turn, so a
  thread's cost, the Usage page and the Usage Limits spend grew far past the real spend. Each turn
  now counts only what it added; a turn whose share rein cannot know is priced from its tokens.
  Turns recorded before this fix keep their old figures. See
  [docs/metering.md](docs/metering.md#cost-provenance).
- **Claude title and commit-message runs no longer fill `~/.claude/projects`.** Every run used
  a new temp folder, and Claude Code kept an empty project for each. Runs now share one private
  folder, and the empty projects earlier runs left are removed.
- **Agents started from a daemon launched inside Claude Code no longer join that session.**
  Claude, ACP and title runs drop the session id, messaging token, task list and effort a Claude
  Code terminal exports.
- **One agent killed for using too much memory no longer takes every session down with it.**
  On Linux and WSL, the kernel kills an agent that hits rein's memory budget. Where the service's
  OOM policy was `stop` (an older systemd, or a `DefaultOOMPolicy=` set that way), systemd
  stopped all of `reind` with it: every thread, terminal and the link to your other devices. The
  service now keeps running (`OOMPolicy=continue`), and the thread shows that a process was
  killed under memory pressure. A service installed by an older release whose policy is not
  already `continue` picks this up when the updated daemon starts.
- **Load warnings respect container and service limits.** Memory warnings and the decision to
  start new work use the same cgroup memory reading, with different thresholds. The load notice
  can warn when a container exhausts its CPU quota even if the host has idle CPUs.
- **Agent limits follow a computer whose memory or CPUs change while rein runs.** After a live
  resize of a VM or container, rein updates its workload budgets. On Linux without cgroup
  delegation, running builds keep their original CPU affinity.
- **Git leaves fewer lock files behind, and says when another git is busy.** On Linux and macOS,
  when rein has to stop a git command that ran too long (a slow commit hook, a stuck checkout), it
  now asks git to stop first and gives it a second to clean up, so `index.lock` and similar files
  are usually removed instead of breaking every later git in that repository. A git that ignores
  that request is still killed after the second and can leave a lock; on Windows rein still ends
  the command at once. A commit that finds another git (often an agent's) holding the index lock
  waits briefly and tries again. It stops if the branch changes or another process stages even
  one more line in the same file. If the lock stays held, rein says "Another git process is using
  this repository" and names the lock. rein never deletes a lock itself. Fetching, asking a
  remote for its default branch, pushing and checking out submodules now give up on a stalled
  HTTPS transfer and never wait on a password or host-key prompt over ssh (your own
  `core.sshCommand` or `GIT_SSH_COMMAND` is kept). A fetch retries once when another fetch raced
  it; a push is never repeated by itself, and one whose connection broke off says it may or may
  not have arrived. Several new worktrees that start from origin at once share one fetch. If a
  submodule checkout fails, rein rolls back the worktree so the agent doesn't start with an empty
  folder. On Windows rein runs Git for Windows' real `git.exe` instead of its launcher, and on
  macOS it skips the `/usr/bin/git` xcrun shim, so each git call starts one process instead of
  two (ADR-194).
- **Stop, Steer and Queue** now show what happens to your follow-ups. Stop holds queued
  messages and offers Force stop if the agent does not respond. Steer waits for the first
  prompt to reach the harness and puts declined messages first. A steer that Claude Code or
  OpenCode reads at its next step stays in the queue until then. Queued replies stay visible
  while the computer confirms delivery. See [Follow-ups](docs/composer.md#follow-ups-the-queue-and-the-outbox).
- The desktop app's logging no longer crashes the app when its stderr is a closed pipe, a closed
  terminal or a full disk (ADR-220).
- **A dead agent no longer leaves cards and spinners behind.** When an agent's process dies, is
  restarted or is detached, its approval and question cards come down on every device instead of
  waiting for an answer that cannot arrive, so the thread can be rewound and its next session ended
  when idle. A turn that ends takes its own open cards with it (the agent is told no, so it is not
  left waiting; a Claude background subagent's card stays up while it runs), and tool calls the turn
  still showed as running are shown stopped, after a daemon restart too; a late update never brings
  the spinner back. Stopped tools keep masked values hidden even after the mask expires.
  Ending a turn never selects “always reject” for an ACP permission. If rein itself hits an
  internal error while running a turn, the turn ends as failed with a note to send again, instead
  of showing Working for good. Live events can no longer reach a client out of order after a
  rewind falls back to a handoff or a conversation is imported (ADR-196).
- **A computer whose clock drifted still connects.** rein-connect only accepts a request signed
  within a minute of its own clock, so a WSL distribution after the Windows host slept, or a
  dual-boot PC keeping local time, could stay offline for good. The daemon now learns
  rein-connect's time from its answers and signs with it, retrying a refused request once at once
  instead of again with the same wrong clock. rein-connect's refusal says how far off the clock is.
- **A token refresh that its caller stopped waiting for still finishes.** rein-connect replaces
  the refresh token on every refresh; a check that gave up after 8 s, or a daemon stopping, could
  drop the new one and sign the computer out about 30 s later. The refresh now runs and saves on
  its own, and a stopping daemon waits up to 2 s for it while it shuts everything else down.
- **Pairing links skip a proxy's TUN address.** With Clash, Surge or sing-box in TUN mode, the
  computer's `198.18.x.x` fake-IP address was offered first, so a phone tried a dead address
  before the real one. It is no longer advertised.
- **Devices stay listed when a tool fails for a moment.** If `adb` or `xcrun simctl` fails or
  times out, the Device tab keeps that tool's last devices beside the error, and taps on a running
  device keep working. An emulator kept this way is first asked which AVD it runs before rein stops
  it or sends it input, since another emulator may have taken its serial, and an emulator or
  Simulator you stopped is not shown running again.
- **Threads keep updating after a bad event or a failed listener.** The app repairs the affected
  thread and keeps the other updates. If the encrypted link still answers, the app gives a busy
  computer up to a minute before retrying. Relay-only connections wait for a sleeping computer
  to come back online and keep retrying through a relay restart.
- **Desktop and browser alerts catch up after a disconnect.** A finished turn or pending approval
  you missed can notify once when the computer reconnects, even if the previous turn was also
  waiting for approval. This includes a subagent still waiting after the parent turn ended.
  If the app cannot tell why a turn ended, it leaves the reason out.
  Streaming text and terminal output also leave the sidebar alone.
- **The IDE never saves the wrong text after Undo.** Each editor tab has its own undo history,
  and opening a file, a reload after an agent's edit, or **Take theirs** is no longer an undo step.
  Before, Undo could put another tab's file, an empty buffer or your older text into the tab, and
  Save then wrote it to disk with no conflict prompt. This also holds when the agent's file has the
  same text as yours. Opening a search hit in a tab with unsaved edits now keeps the edits instead
  of reading the file again.
- **Files keep their line endings in the IDE.** A CRLF file no longer shows as unsaved as soon as
  it opens, saving it keeps CRLF instead of rewriting every line as LF (even after you save it down
  to one line and undo that), and an agent's edits to it reload into the open tab again. A file
  with mixed endings is saved byte for byte until you change it.
- **A tapped pairing link can no longer add or switch a computer on its own.** On the phone, a
  `rein://pair` link from a web page, chat or email now opens Add a computer with a card that names
  the computer and its address, says whether it is new or replaces the one you paired by link, and
  changes nothing until you tap **Connect** or **Pair**. If you paired another computer meanwhile,
  the card shows the new facts and asks again. Expired or damaged links are refused with no card. A
  link that arrives while the app is in the background waits until you look at it, and release
  builds refuse daemon-and-token links. See
  [docs/mobile.md](docs/mobile.md) (ADR-230).
- **Windows CI no longer fails at random on the resource-limit tests.** The CPU cap test
  measured the worker's whole life, including the burst Windows allows a new job before it
  enforces the cap, so it sometimes read 0.34 cores for a 0.25-core cap. It now measures a
  two-second window after that burst, inside a 1-core parent so a broken cap reads 0.5 or more.
  The Playwright test starts Chrome once with no limits before the run inside a thread's jobs, so
  a cold Chrome start on a fresh runner no longer hits a 15 s launch timeout; it now prints how
  long each step took.
- **Codex turns stop showing Working when the app-server exits.** rein reports the exit and
  starts a fresh process for your next message. A reconnect or a stray line from a launcher
  no longer marks the turn failed. Approvals disappear when Codex resolves them, and unfinished
  tools stop showing Running when the turn ends.
- **The model picker stays open after you choose a model.** You can adjust reasoning or speed
  right away, or try another model. If you choose several in quick succession, rein keeps your
  last choice and waits for the computer to accept it before applying your reasoning or speed
  changes. Press Escape, click outside or click the model control again to close it.
  On a phone, tap Done or swipe down.
- **A failed tool call no longer marks the thread failed, like T3 Code.** When a command exits
  non-zero, a search finds nothing or a call is denied, the agent reads the result and carries on,
  so the thread keeps showing that it is working instead of turning red as Failed (and counting
  as needing you) until the turn ends. The tool's row still says it failed, quietly, with a faint
  tint on its icon. Only an error of the turn itself shows the thread as failed.
- **New threads keep your default permissions.** Full access now stays selected after a reload,
  a change of computer or a late reply from an agent that supports it. If the harness can’t
  use your choice, the composer names the fallback or tells you when no mode is compatible.
  A choice you make for one draft stays with its text, even in the prompt stash.
- **CLIProxyAPI works outside rein.** Routing Codex, Claude Code or OpenCode with an access key
  updates the files other tools on that computer read, so they can use the proxy without asking
  you to sign in again. Turning routing off restores your previous sign-in. If you changed
  the endpoint or signed in elsewhere, rein keeps your edits and saves the old sign-in in
  a private backup.
- **Computer names stick after a refresh or reconnect.** The hosts menu and Settings keep the
  name you saved while rein-connect catches up. You can also clear a computer's name in
  Settings → Devices to use its host name again.
- **Claude turns no longer stay Working on a frame rein could not read, and Claude's API errors say
  what happened.** A gateway's `null` or fractional token counts, or a reply cut in the middle of
  an emoji, no longer lose the line; a turn whose result still cannot be read ends as failed
  instead of running forever. Text a shell wrapper prints to Claude's output is ignored rather
  than shown as an error (100 such lines in a row end the session with one message). An MCP
  server's question rein cannot show is cancelled, so the tool that asked does not wait forever.
  An expired Claude login says to sign in to Claude on that computer, a failed turn shows the
  reason Claude gave, and a CLIProxyAPI cooldown ("All credentials … are cooling down (reset
  after 1h2m3s)") or other terminal 429 pauses the thread until the reset. A successful Claude
  retry clears the earlier limit, so the thread can continue. A plan
  window used up while extra usage pays for the turn no longer pauses it. Resumed sessions wait for
  rein's tools to connect before the first request. rein prefers a private folder for the MCP
  config and removes day-old copies you own. On Windows, an administrator-owned folder no
  longer blocks startup, and cleanup skips files owned by a group.
- **Busy terminals keep their connection.** A large terminal history can no longer disconnect
  a paired phone or computer when it catches up. The previous screen stays visible
  while history loads, and an interrupted transfer starts again on reconnect.
  Two views of the same terminal can reconnect together without one freezing.
  Small bursts of output travel together, and the exit message follows the last line.
- **A terminal keeps working after the connection drops.** It used to freeze silently: no output,
  and typing went nowhere. Now it stays on screen with a quiet "Reconnecting" line and picks up
  where the shell is when the connection returns, sized to your window again. If the terminal
  closed while you were away, it says so instead of opening a new shell. A resize the computer
  missed is sent once more.
- **Large pastes reach the terminal in one piece.** A paste is sent in pieces of up to 32 KiB, in
  order and never inside a character, and keys you type meanwhile wait behind it. If the
  connection stops a paste part way, rein tells you, and a program in paste mode is told the paste
  ended so it does not treat later keys as pasted text. The phone's Paste key now pastes the way
  the desktop does.
- **Mouse clicks reach older terminal programs.** Programs such as htop and mc that use the classic
  mouse encoding now get every click and wheel turn.
- **Agents stop when the daemon dies.** If rein crashes, is killed or is force-quit with the
  desktop app on macOS or Linux, the agents it started normally stop within seconds. Before
  continuing their conversations, rein checks for leftover agents and detached jobs. It keeps
  records for retry when it cannot verify ownership, list processes or confirm a process
  exited, and never ends a process it cannot read. When a session ends normally, the search spares jobs whose sockets it cannot check. See
  [docs/load-warnings.md](docs/load-warnings.md#agents-stop-when-the-daemon-dies) (ADR-021,
  ADR-202).
- **File checkpoints never hold up a message for long, and old ones survive `git gc`.** With Labs →
  Rewind files on, the checkpoint taken before each message now gives up after 5 seconds: the
  message is sent without one, and **Revert files too** for that message says it took too long.
  Each checkpoint only reads the files that changed since the last one, so a large checkout is
  fast from the second message on; one that ran out of time keeps reading in the background so
  the next message gets its checkpoint. A slow or failing git no longer starts one git process per
  file. Each checkpoint is kept in its repository under `refs/rein/checkpoints/` until rein's
  30-day retention removes it, so `git gc` can no longer delete a checkpoint you can still
  rewind to. These refs are not fetched or pushed by default, but a `git push --mirror` or a
  `refs/*` refspec sends them, untracked files included. A turn's snapshot record is written
  whole, so a crash cannot leave half of one, and two captures for one turn no longer drop each
  other's files. See
  [docs/rewind.md](docs/rewind.md#checkpoints-stay-quick) (ADR-223).
- **MCP servers come back after they crash, and Stop stops their tools.** A stdio MCP server
  that crashed or was killed, or a hosted server that forgot its session after a redeploy, used to
  fail every call (while Settings still showed it as running) until you changed it or restarted
  rein; now rein starts it again on the next call or health check. Stopping a turn now tells the
  MCP server to stop the tool too, a server that answers but keeps its stream open no longer holds
  the call for five minutes, and stopping or restarting an `npx`, `uvx` or `docker run` server
  ends the real server instead of leaving it running. Long results from rein's own tools are cut
  with a note instead of being refused by Claude Code, and an agent that works for more than a day
  keeps its rein tools. See [docs/mcp.md](docs/mcp.md) (ADR-224).
- **An Antigravity turn that failed inside agy shows as failed, with the real reason.** agy says a
  turn finished even when it died on a network drop, a 502, a quota error or an account that needs
  verifying, so a half-written reply looked complete. rein now reads agy's own record of the turn
  when it ends: a quota error becomes a usage limit with its reset time (and resumes on its own), a
  network drop or server error is a failure you can retry, and a conversation the model no longer
  accepts continues on a fresh session with the thread's history. If agy's record can't be read,
  rein behaves as before. See [docs/acp.md](docs/acp.md#antigravity-failures) (ADR-213).
- **The sidebar stays quiet while agents and terminals work.** A thread row now redraws only when
  its own thread changes: streamed replies, terminal output and another computer's activity redraw
  no row, one thread's change redraws one row, and the thread list no longer redraws for another
  computer's streaming at all. Saving threads on this device now encodes only the summaries that
  changed, and a thread whose turn is running is saved when the turn ends or the app is put away
  instead of every 5 seconds. The browser tab's unread count is no longer recounted on every
  update.
- **A streamed reply no longer restyles much of the window on each new block.** Two chrome
  rules asked the window's root whether the sidebar or right panel was open (`.q-app:has(…)`), so
  every paragraph, list item or code block an agent added made the browser restyle each sidebar
  row's title and time, every button and every tooltip trigger in the thread, more as the reply
  grew. The app now marks those states itself, and a new block restyles only itself (about 3
  elements instead of 25 on desktop and 28 to 66 on a phone, measured in Chromium). The window
  looks the same.
- **A slow relay database no longer freezes your open sessions.** Opening a session to one
  computer, or a computer reporting thread activity, used to make the relay wait on its database
  before reading anything else from that connection, so streams and terminals from your other
  computers stalled with it. That work now runs beside the connection; data sent right behind a
  new session still arrives in order, even when a session is closed and reopened before the relay
  has answered. At most half the relay's database connections check new sessions at once, and a
  computer that reconnects keeps one queue of thread activity, so an older state never replaces
  a newer one (ADR-218).
- **A relay connection closes when its sign-in ends.** When a copied sign-in token is used, rein
  ends that sign-in, and now its open relay connections close too. The relay also re-checks
  every open connection every 5 minutes and closes any whose sign-in was revoked or ran out,
  with close code 4001 (ADR-218).
- **A computer flooding thread activity no longer floods phones.** The relay turns at most 120
  activity updates per computer per minute into alerts (`REIN_CONNECT_RATE_ACTIVITY_PER_MINUTE`)
  and sends each thread's latest state when the minute is up (ADR-218).
- **Removed devices and computers are deleted after 30 days**, with push registrations that no
  live device owns, and ones a phone has not renewed in 270 days
  (`REIN_CONNECT_REVOKED_DEVICE_RETENTION_DAYS`, `REIN_CONNECT_PUSH_DEVICE_RETENTION_DAYS`;
  ADR-218).
- **One device can no longer make the relay refuse everyone's requests.** Signed-request proofs
  are remembered per device, so a device that sends too many is refused on its own, a device
  waiting for approval takes no room, and rate limits count an IPv6 client by its /64. With
  `REIN_CONNECT_TRUST_FORWARDED_FOR=true` the relay now reads the client address your proxies
  wrote (`REIN_CONNECT_FORWARDED_FOR_HOPS` entries from the right of `X-Forwarded-For`, 1 by
  default), not the leftmost one, which the client chooses. **Check this when you upgrade:** if
  you trust `X-Forwarded-For` and two proxies append to it (a CDN such as Cloudflare in front of
  a reverse proxy such as Traefik), set `REIN_CONNECT_FORWARDED_FOR_HOPS=2`. Otherwise everyone
  behind one CDN edge shares that edge's rate limits. Every way into the relay must pass through
  that many proxies. The Compose, Coolify and Helm files now pass this setting and the other new
  ones through (ADR-218).
- **The thread view keeps the newest output in sight, and lets you read.** It follows the end
  whenever anything below grows: the composer gaining lines or a tray, an image decoding, a code
  block highlighting after the reply ends. Scrolling up even a little (wheel, finger, Page Up,
  Home, the scrollbar) stops following, so the next token no longer pulls you back; reaching the
  end, End, or the new **Jump to latest** button follows again.
- **A late fork or side chat no longer pulls you away.** If you opened something else while a fork
  or a side chat was being made, you stay there and a toast offers to open it. Pressing Fork twice
  makes one fork, and a `/btw` question asked just before switching threads no longer clears the
  other thread's box or words you typed meanwhile.
- **Nothing you add to a message disappears without a word.** A long paste into a full attachment
  tray now lands in the box as text, files dropped, picked or captured past the 10-file limit are
  named in a toast, and a message over the computer's 8 MiB limit says it is too long and keeps the
  draft instead of failing to send.
- **A draft's small attachments survive the daemon's daily sweep.** A file up to 768 KiB keeps its
  bytes with the draft, so reopening the draft a day or more later uploads it again instead of
  asking you to attach it again. These copies stay within 1.5 MiB across all drafts, give way to
  draft text and settings when the browser's storage is full, and are forgotten when you sign out.
- **Saved threads keep saving after the browser closes their storage.** When a phone's WebView or a
  browser closes the saved-threads database (storage pressure, site data cleared, the app put
  away), rein opens it again instead of failing every save until a restart, and another tab's
  upgrade is no longer blocked.
- **A setting saved in one tab is no longer erased by another.** Shortcuts, notification switches,
  the sidebar's project order and sorts, thread row items and per-thread tool call modes now save on
  top of what another tab saved, and update when another tab changes them.
- **A message sent while a thread rebuilds no longer shows twice.** After a phone cold start or a
  reconnect that reloads a thread from scratch, the message you had just sent stayed as a second
  bubble below the transcript; it now shows once.
- **Chat images are downloaded once.** An image that scrolls back into view, a thread opened again
  or a viewer paged back and forth uses the copy already downloaded this session (24 MiB on a
  phone, 96 MiB elsewhere), an image that leaves before it loads stops downloading, and a large
  image on a slow link fails only when no bytes arrive for 30 seconds. A phone's tray tiles draw a
  small copy of a photo instead of decoding the whole photo.
- **A Claude message is never silently skipped.** Each message rein writes to Claude Code now
  carries its own id, so a message sent again onto a resumed conversation cannot match one Claude
  already has and be skipped. If Claude still marks a message done without running it, the turn
  fails at once with "Send it again to retry" instead of staying Working until the 15-minute
  silence check (ADR-214).

- **A cleared worktree is never deleted with a file moved into it, or before its five minutes.**
  A file renamed into the moved checkout's top folder after its last check (keeping an older
  modification time) now keeps it in `.rein-trash`, as a write anywhere else already did, and a
  daemon restarted inside the five-minute wait deletes it only when that wait ends. A commit that
  waited out another git's lock no longer runs past its time while it checks the branch again.

## 2.7.0 — 2026-12-15

The right panel gets a real browser and a device viewer, and you can add another computer over
SSH from the desktop app. Agents keep working toward a `/goal`, delegate to your other computers,
and show every subagent in one Subagents tab. Workflows (Labs), 1Password references and private
secret cards, preview tunnels, project actions, thread groups, themes and window capture round out
the release.

### Added

- **Subagents everywhere, like T3 Code.** The Subagents tab lists every subagent of a thread,
  rein's own and the harness's own (Claude's `Agent`, Codex's and OpenCode's subagents), with the
  finished ones folded away. Hover a row for its task and progress, stop a running one, open a
  harness subagent's transcript, and send a finished rein subagent a follow-up. A subagent's own
  subagents are listed under it. On a phone the same rows have the same actions.
- **Subagents on another computer.** A thread can hand work to another of your computers: from
  the Delegate dialog (pick the computer first, then its harness, model and project) or by the
  agent, which can ask which harnesses and models each computer has. The child runs there as a
  thread of its own; its questions ask on your thread's card, and you can stop it or follow it up
  from here.
- **`/goal` keeps the agent working until a goal is met.** In a Claude Code, Codex or OpenCode
  thread, send `/goal <what done looks like>` and the agent keeps going across turns until it is:
  Claude Code uses its own `/goal`, and for Codex and OpenCode rein starts each next turn itself,
  up to 20, until the agent says the goal is met or what blocks it. `/goal` shows the goal,
  `/goal clear` removes it, and Codex and OpenCode goals can be paused and resumed. A line above
  the composer shows the goal with Pause, Resume and Clear, the goal survives a restart, and you
  are notified once when it is met or stops, not after every turn. A goal waits while the thread
  waits on CI, a background task or a subagent, and uses no turns until then. The prompts rein
  writes for it show as rein's, on one line, with the turn number. A restart doesn't pause it,
  and Stop, Settle or a harness switch pauses it so no turn starts by itself. While the agent
  works, the send button says that `/goal` stops the running turn. Claude Code's reply to
  `/goal` no longer shows as an error. See [docs/composer.md](docs/composer.md#goals) (ADR-144).
- **Add a computer over SSH from the desktop app.** In Settings → Hosts → Add host → **Over
  SSH**, type `user@host` or an SSH alias. rein uses your own `ssh`, config and keys (never a
  password), shows a new computer's key fingerprint before trusting it, and **Test connection**
  says which harnesses its login shell is missing. It then installs a signed reind there (or
  keeps a newer one), starts it (an older one is replaced and restarted only while no turn runs
  there), and connects through an SSH tunnel the app keeps open and reconnects after sleep.
  **Pair again** shows when the computer refused this app. **Remove** revokes every key this app
  paired with the computer and closes the tunnel; a key it couldn't revoke is remembered and
  revoked when you add the computer again.
  It says when rein would stop while you're signed out of the computer (`loginctl
  enable-linger`), and works with an SSH `ControlMaster` for computers behind 2FA. A rein
  service you set up there on another port or data folder is restarted as you set it up, and
  demo mode opens no tunnel. Linux and macOS computers. See docs/computers.md (ADR-142).
- **A real browser beside the thread.** The desktop app on macOS and Windows has a **Browser** tab in
  the right panel: tabs, an address bar, back, forward and reload, and Phone, Tablet and Desktop
  viewports. `localhost` means the thread's computer, so a dev server on another computer opens
  through the preview tunnel. **Pick an element** adds it to your draft with a picture of it, and
  **Draw on a screenshot** opens the drawing editor on a capture of the page. Pages keep their own
  cookies and storage and can never reach rein. `localhost` links in messages open there too. In
  **Settings → Labs → Agent browser access** (off by default) a computer's agents get tools to open,
  read, click and type in their own tabs while you watch; **Take control** pauses them until you
  give the tab back. Linux, the phone and the web app say the browser is in the desktop app for now.
  A page from another computer's thread is not sent to your own computer's `localhost` or network,
  even by a redirect or a link: a link to one of the thread's servers goes through the tunnel
  instead. This covers the pages a tab opens, not the images, scripts and frames inside them, and a
  site name that points at your network is taken at its word ([known limits](docs/browser.md#known-limits)).
  On the phone, a `localhost` link opens that server's page from the Preview tab's server list; the
  hosted web app lists the thread's servers there and says where the page can open.
- **1Password references and private secret cards.** Write `op://vault/item/field` instead of a
  token in an MCP server's environment variables or headers, or an ACP agent's environment: your
  computer reads it with the 1Password CLI when that process starts and never stores the value.
  It works with the 1Password app, a service account or a Connect server. **Settings → Secrets**
  shows whether `op` is installed and signed in, and tests a reference. When an agent needs a
  value only you have, it now asks in a private card in its thread, on any of your devices:
  what you type travels end-to-end encrypted to a private file on that computer for a day, and
  never into the thread, its history or the logs. If the agent prints a masked value, even split
  across pieces or inside a tool's arguments, its thread family shows `[redacted]`; other threads
  are left alone. A computer whose secret folder is not private keeps running with cards off, and
  Settings → Secrets says why. The thread shows **Needs
  input** while it waits, until the last card or question it waits on is answered, and a
  subagent's card shows on its parent too, through a restart, a snooze and your phone's alerts. See
  [docs/secrets.md](docs/secrets.md) (ADR-151).
- **Watch and drive a computer's emulators, phones and Simulators beside a thread (Labs).** Turn on
  **Settings → Labs → Devices** for a computer, and its threads get a **Device** tab: pick an
  Android emulator, a plugged-in Android phone or an iOS Simulator, start or stop it, and see its
  screen live. Click to tap, drag to swipe and type while the screen has focus, with Back, Home,
  Recent apps (and Rotate for emulators) in the tool bar; on the phone it is view and tap. iOS
  Simulators are view-only for now, and watching or driving needs a device paired with terminal
  access. The tab says which tools the computer is missing (adb, the Android Emulator,
  Xcode) and how to install them. **Agents can use devices** gives the agents on that computer
  tools to list devices, take a screenshot, tap, swipe and type. The screen only streams while the
  tab is open. See [docs/devices.md](docs/devices.md).
- **Workflows (Labs).** Chain agent turns, shell commands and questions for you in a TOML file in
  the daemon's `workflows` folder, then start it from **Settings → Tools → Workflows**, on a
  schedule, from a webhook or with `reind workflow run`. Each finished step is saved, so a restart
  picks the run up where it was; a command that was running when the computer stopped is marked
  Interrupted and runs again only when you choose **Retry step**. Questions show at the top of the
  page and raise a notification. Values from a form or a webhook reach commands as environment
  variables, never as command text. A message you send to a step's thread is yours: the step waits
  only for its own turn, and cancelling the run never stops your turn. Turn it on per computer in
  **Settings → Labs → Workflows**. See [docs/workflows.md](docs/workflows.md) (ADR-152).
- **Settle, snooze and pin many threads at once.** In the sidebar, `⌘`-click (`Ctrl`-click off a
  Mac) picks threads one by one and `⇧`-click picks a run of them; right-click any picked thread
  for Pin, Unpin, Settle, Un-settle, Snooze and Wake on all of them, each saying how many it
  applies to when not all. On the phone, long-press a thread and choose **Select**: tap threads to
  pick them and use the bar at the bottom to settle, snooze or pin them. Escape, the bar's close
  button or opening a thread ends the selection. Press-and-drag from a row's Settle button now
  also works while threads from several computers are listed. Each computer gets its own threads'
  requests, side by side, so one that is slow or offline holds up no other, and each request and
  its Undo reach that thread's computer even if another comes to the front meanwhile; anything
  that did not change is said once, with the computer and the reason, and Settle, Snooze and
  Unpin keep their one Undo (ADR-146).
- **Project actions from a checked-in `rein.json`.** A repository can name its setup, dev, test
  and cleanup commands, worktree defaults (base branch, submodules) and an icon in `rein.json`.
  Run an action from the ▷ menu in the thread header (on a phone, at the top of the ⋯ menu); its
  output opens in a terminal. A setup action runs when rein creates a worktree for your thread, and
  cleanup runs in a thread's worktree when it settles. Nothing runs until you review the file's
  commands and approve that exact content on that computer; if the file changes, even while an
  earlier command runs, rein asks again before the next one starts. Commands work as written on
  Windows `cmd.exe`, quotes included, and finish there with nobody watching; a command of several
  lines runs each line in turn, so `npm ci` on one line and `npm run build` on the next both run.
  **Settings → Projects** shows each project's file and lets a project or the computer override its
  settings. See [docs/project-config.md](docs/project-config.md).
- **See a dev server running on another computer, from any device.** When the agent or a terminal
  in a thread starts a dev server, the thread's **Preview** tab lists it under **Servers** as
  `localhost:<port>`. **Open** shows the page right in the tab: directly on the same computer, and
  through a local forward on the desktop and phone apps, which carry the page over the same
  encrypted connection (hot reload included). The phone's button reads **Open on this device**.
  The hosted web app lists the servers and says to open them in the desktop or phone app. Each
  computer has a **Preview tunnel** switch in **Settings → Sharing & access**, on by default;
  opening a server from another device needs terminal access. The computer checks that the port
  still belongs to the thread right before each connection, and reaches it only on the address
  the thread's server listens on. A server that restarts on save keeps its page, and **Reload**
  brings a page back after a longer restart. Set `REIN_PORT_DISCOVERY=0` on a computer to stop it
  looking for servers. See [docs/dev-servers.md](docs/dev-servers.md).
- **MCP Apps in threads.** A tool that comes with an MCP App now shows it under the tool call, on
  the desktop, the phone and the web app, also through rein-connect. The app runs sandboxed with
  only the network it declared, can call only its own server's tools as far as the thread could,
  and asks you before a tool that changes things, a link or a message to the thread, showing the
  exact arguments. Your computer looks the app up in its own thread history, so a device can't
  point it at another server, and an app stops for good once its server is given another endpoint
  (a new value for one of its variables or headers counts) or replaced. A rename keeps it. For a
  shared server, the computer that owns it does the checking. A shared server never takes the name
  of one you set up yourself. Turn a server's apps off in Settings → MCP; open apps close at once,
  and the switch stays with that server through a rename or a shared server's new name here. See [docs/mcp.md](docs/mcp.md#mcp-apps).
- **Math in replies.** Formulas like `$E = mc^2$` and `$$…$$` are typeset; prices such as
  "$5 and $10", links (bare URLs too) and citations like `\[1\]` stay text (`$A[i][j]$` is still
  math), and copying keeps the TeX exactly as written and the paragraph breaks. A `math` fence works inside lists and
  quotes too. Turn it off in Settings → Appearance to see the TeX as written. It loads only
  when a reply has math.
- **A notice when a computer runs short.** When one of your computers is low on memory or disk
  space, or overloaded, a quiet notice at the bottom of the sidebar (a pill on the phone) says so
  and names the computer. It lists the agents using the most, with a **Stop** that ends one to
  free the computer, and marks their threads in the list. Hide it until it clears, for an hour or
  until tomorrow; a worse problem shows again. A message queued behind a stopped agent runs
  once, on a fresh agent (with the conversation, for a harness that cannot resume one), and Stop
  only ends processes it can confirm are that agent's, and only the agent you chose. On Linux,
  every agent starts with a higher OOM score, so the kernel picks an agent before the daemon or
  your other programs when memory runs out. See docs/load-warnings.md.
- **Rename a computer once, and every device shows it.** Choose the pencil on a computer's row in
  **Settings → Hosts**, or **Rename …** in the hosts menu, or run `reind name "Big box"` on the
  computer. The sidebar, the hosts menu and Settings show the new name on all your devices at once.
  A computer that is out of reach takes the name the next time it connects, and signing it in again
  keeps the name. A name you gave a computer's row in Settings → Devices before this becomes the
  computer's name. Leave the name empty, or run `reind name --reset`, to use the computer's host
  name again (ADR-141).
- **Thread groups (Labs).** Turn on **Settings → Labs → Thread groups** for a computer to keep
  threads with a shared goal together in the sidebar, across projects and computers, as in T3
  Code. Add a thread from its menu, the palette or by dragging it onto a group; take it out the
  same way. A group's heading folds away and then says its most urgent status, and its menu
  renames it, pins it, starts a new thread in it or ungroups it. Forks join their source's group.
  A group whose threads are all settled is no longer offered. Each computer has its own switch,
  and turning it on changes nothing else there. A rename, an ungroup or a group pin reaches
  every online computer at once and a computer that was offline when it is back and has sent its
  up-to-date list; an ungroup delivered late leaves threads added to the group since, and a
  late pin skips a thread that left the group. Unpin group offers one Undo for the whole group.
- **Themes, your own theme and custom CSS.** Settings → Appearance now offers Quiet, Paper, High
  contrast and Graphite, each with a light and a dark half. **Create theme** picks four colours
  per mode (page, sidebar, text, accent); rein works out the rest and keeps metadata, links and
  status colours readable, and says when the colours you picked leave some text short of 4.5:1,
  and in which mode. Code blocks and the terminal stay readable on your colours too.
  Themes export and import as JSON. **Custom CSS** (desktop and web)
  applies your own styles on this device and refuses anything that loads from elsewhere. If a
  theme or sheet breaks the window, press ⌘⌥⇧0 / Ctrl+Alt+Shift+0 or open rein with
  `?safe-mode`. The saved theme paints before the app loads, so nothing flashes. See
  [docs/appearance.md](docs/appearance.md).
- **A colour per computer.** Give each computer one of six colours. It is saved on that computer,
  so every device shows it as a small square next to its threads and folders, and you can tint
  the title bar with the open thread's computer colour.
- **Suggested next prompt.** After a Claude Code or Codex turn finishes, the empty composer shows
  the message you're likely to send next, in place of its placeholder. Press Tab or Right Arrow
  to take it into the box, or Escape to dismiss it; on a phone, tap **Use suggestion**. Nothing
  is sent until you send it. Each suggestion is one cached request against your plan, made the
  way the harness itself makes it, and skipped near your account's limits. Turn it off per
  computer in **Settings → Threads → Suggest next prompt**. It needs Claude Code 2.1.341 or Codex
  0.165 or newer; older versions don't suggest. Suggestions stay in the computer's memory and
  are never saved to disk.
- **Capture a window into your draft (desktop).** Turn on **Settings → Window capture**, switch
  to any app and press `⌘⇧⌥C` (`Ctrl+Shift+Alt+C` off a Mac, or a chord you choose): rein
  captures that window, comes to the front and attaches the picture, named after the app and
  window, to the draft on screen. Optionally it also attaches the text the app shares with
  accessibility tools, bounded in size and time. On macOS, Settings shows whether Screen Recording
  and Accessibility are allowed and opens System Settings for them; Windows needs nothing; on
  Wayland Linux each capture goes through your desktop's window picker and the shortcut through
  its GlobalShortcuts portal (or a desktop shortcut that runs `rein --capture-window`). X11 is not
  supported. A capture only ever goes to the draft and computer that were in front when you
  pressed the shortcut, or, with no draft on screen, to the project you pick in the chooser; when
  rein can't be sure of the window, the draft, the computer, its host or your consent, it attaches
  nothing and says why. App text comes only from the window in the picture (a tab switch while it
  is read drops it), skips password fields and anything an app can't classify, and reads only what
  documents show; turning capture off drops captures still on their way. On Wayland, Settings
  shows the keys your desktop actually bound and says when they clash with a rein command
  (ADR-154).

### Changed

- **Claude's approvals ask instead of being refused.** A Claude subagent's permission request,
  and Claude's own, used to be turned down at once ("Claude requested permissions … but you
  haven't granted it yet"). They now wait on the thread's approval card, naming the subagent that
  asks, and Claude carries on once you answer. Claude's questions and plans get their own cards.
- **Subagents inherit the thread's permissions.** Every subagent runs in its parent thread's
  permission mode as it is when the subagent starts or is followed up, on this computer or on
  another one, full access included. There is no separate limit for other computers' subagents
  yet.
- **Deny and Cancel on an approval card mean deny and cancel.** A harness's Deny or Cancel button
  (Codex's, for one) used to approve.
- MCP tool hints (`readOnlyHint` and the rest) now use MCP's spelling: a server's read-only hint
  was being dropped, and harnesses never saw rein's own.
- **The UI starts with half as much JavaScript.** Secondary screens (Pull requests, Issues, MCP
  servers, Skills, Memory, Pairing, Welcome, Right panel), dialogs, sheets, image viewers,
  `ThreadPane`, `NewThreadView`, the forge HTML sanitizer (`parse5`), post-paint background
  watchers and non-startup translation namespaces now load on demand with skeletons and idle
  preloading, cutting the startup bundle from 896.4 KB to 448.3 KB gzip (−50.0%). `bundle:check`
  now enforces a 520 KB gzip startup budget, verifies emitted module IDs against lazy-only modules,
  guards startup code against non-startup i18n namespaces, and checks that every lazy screen awaits
  each namespace its code reads, so no screen shows a raw key on its first render. A dialog whose
  code is already loaded opens at once, and focus returns to whatever opened a dialog when it closes
  ([docs/performance.md](docs/performance.md)).
- **The new-thread screen looks like T3 Code's on desktop and phone.** The heading asks "What
  should we build in ‹project›?" with the project as an inline picker (a search list on desktop),
  and "or start without a project" sits under it. When the sentence does not fit, it stacks. The
  composer sits just above the middle of the view, so notices no longer move it, and it slides
  down while the thread starts. The row under it holds the computer, **Local** or **New
  worktree**, **From origin** and the permission mode. A draft opened over a thread gets the same
  heading. On a phone the heading sits in the middle of the screen with the computer under it,
  and the composer waits at the bottom. The box asks "Ask anything".

### Fixed

- **Two computers with the same name stay two computers.** Signing a second computer in under a
  name another signed-in computer already uses, such as "Ubuntu" on two PCs, no longer takes over
  the first computer's place on your account (ADR-141).

## 2.6.0 — 2026-12-12

One sidebar now groups projects by repository across your computers. Skills and MCP servers
sync within seconds, and you choose which computers can share encrypted MCP secrets. You can
rewrite a draft before sending it and drag the desktop window again on Windows and macOS.

### Added

- **Enhance a draft before sending it.** Use the wand in a new thread or a reply to rewrite the
  text. Review the result, edit it or undo the rewrite. If you keep typing while the model works,
  your edits win. Choose the model and customize the template in **Settings → Chat → Prompt
  enhancement**. The request leaves out attachments and chat history.
- **MCP servers sync between your computers, secrets included.** With Settings → Account → **Sync
  skills and MCP servers** on, a server you add, change, switch on or off, or remove on one
  computer shows up on your others within seconds. Its tokens and other secret values are
  encrypted on your computer for each of your other computers you confirmed, so rein-connect
  passes them along without being able to read them. Secrets flow between two computers once you
  confirmed each on the other, comparing key fingerprints: the MCP page on a computer that has
  them asks **Send MCP secrets to …?**, and the new computer then asks **Accept MCP secrets from
  …?** (either may go first). Until then, and until the values arrive, the new computer lists the
  server as **Waiting for secrets**, does not run it, and says what will help: accept a computer
  here, confirm this one on another, or a computer to come online, naming the computers that
  hold that server's change. A computer trusts only
  computers you confirmed on it, with no exception; what another computer says only makes it ask
  you, and a computer rein-connect adds on its own gets nothing and runs nothing. Changes from your
  other computers reach a computer through one confirmed on both sides with it, removals included,
  even through a computer that never had the server; a confirmation that arrives while this
  computer still knows the other one's old key is kept, so the question still comes. A keychain that
  fails halfway through an update never leaves a server with old and new values mixed, nor running
  with the old ones, nor stopped; a computer whose key changes gets its values again once you
  confirm its new fingerprint (what was encrypted with its old key no longer counts); a sync too
  big for one request (a first sync, or a server sent to many computers) goes out in several; and
  a server too large to sync is held back alone, with the reason on the page. The MCP page
  says where a change came from, and when two computers changed the same server (even only its
  token), or both already had one with the same name but different settings or tokens, nothing is
  lost: both versions are kept until you choose. Signing in to another account removes the
  servers that came from the previous one instead of sending them on. Revoking a computer deletes
  what was encrypted for or by it. Needs the rein-connect update.

- **Skills reach your other computers within seconds.** rein-connect now tells your other
  computers the moment one of them pushes a skill change, and they fetch it at once instead of
  on their next five-minute check. A hand edit or `npx skills update` is noticed about a second
  later instead of within 30 seconds. With both computers online, a change usually shows on the
  other one in about two seconds, and its Skills page says "Synced just now".
- **On and off sync too.** Turning a skill off on one computer turns it off on the others, and a
  skill you turned off is not installed on a computer that gets it for the first time. For each
  harness the latest choice wins, so two computers switching different harnesses of one skill at
  the same moment both keep their change. Switching one harness shares that harness only, so a
  computer without Codex never turns Codex off elsewhere. A harness a computer does not have is remembered there, and if you
  reinstall it, it follows the choices made while it was gone.
- **One switch for it all.** Settings → Account → **Sync skills and MCP servers** turns sync on
  or off for your whole account (on by default). While it is off nothing is sent or fetched, and
  rein-connect decides it, not a notice that might not arrive: each sync asks once, the upload
  carries the answer, and rein-connect refuses one that was answered before the switch went off
  and stores nothing more from it, not even a conflict. Every download says which answer it
  belongs to and is used only if that is the one the computer got, so nothing rein-connect read
  after the switch went off is ever applied, and the status says sync is off. Each computer keeps
  the skills it has. The switch saves on its own and never touches "Require approval for new
  devices"; a change still waiting when you sign out or into another account is dropped, never
  sent to that account. Each sync runs as the rein-connect session it started with: if you sign
  out or into another account while it runs, it stops, and nothing it was sending goes to the new
  account, not even on a retry. Signing out, into another account, or in again starts skill sync
  over: the new sign-in syncs from its beginning, whatever the last one's switch said. Turning
  sync off and on again in the middle of a sync no longer sends its skills a second time. Until rein-connect is
  updated, Settings says the switch needs that update instead of offering one that would not
  stick.
- **One full re-sync after this update.** The first time each computer runs this version, it
  forgets where its skill sync had got to and syncs everything once more with the account
  signed in (it fetches every skill and sends what it has). Nothing is lost or duplicated; it
  only makes sure no computer carries over a place in another account's history.

### Changed

- **Threads, dialogs and settings are easier to read on desktop and phone.** Approval buttons
  stay visible on smaller screens, and the start screen has a single project picker.
- **Every computer's projects in one sidebar, like T3 Code.** With several computers connected,
  the sidebar and the phone's inbox list all their projects, not only the one in use, and a
  repository you have on two computers is one project whose threads say which computer they are
  on. A computer with nothing on it no longer shows "No projects yet" while another one has
  projects and threads. New thread in a project starts on the right computer, and the draft has a
  Computer choice that moves it (and what you typed) to another one. The new-thread chooser lists
  every computer's projects and no longer switches the whole app. New chats start on the computer
  you last chose, and a thread that finishes starting later never changes that. While Add
  project adds, clones or imports, it shows only that work, on its computer; close it or choose
  Continue in background and the work finishes by itself with a message, on the computer it was
  started on, also when that computer's connection dropped or its daemon restarted meanwhile
  (the message comes once it is back), or the connection dropped before the computer answered the
  start. In that last case rein takes up only the clone or import that the computer says came
  from this very start (each start carries its own id, which the daemon now echoes), never
  another device's clone of a repository with the same name or its import; when the computer
  can't say (nothing of this start, or an older daemon), a message says rein couldn't confirm
  the work started, and anything it added still appears in the sidebar. While that computer is
  away, Add project lets you choose
  another one; the work goes on there and ends in a message, and the dialog shows the chosen
  computer's form. Resizing the window across the phone width keeps the dialog and its work as
  they were. See [docs/computers.md](docs/computers.md) (ADR-134).
- **Switching computers is instant.** Choosing a computer that is already connected brings it
  forward at once, without asking rein-connect again or reading its projects again, and the
  sidebar selection stays where it was.
- **A secret in one skill no longer stops sync.** That skill stays on the computer it is on, the
  status line names it and the file and line to fix (each one, when several are held back), and
  every other skill still syncs both ways.
- **The skills CLI's folder gets the synced version.** A skill folder rein did not make (the one
  `npx skills add` keeps in `~/.agents/skills`, or your own) is brought up to the version another
  computer synced, as long as nobody changed it on this computer. A folder you edited, or one
  with more in it (a `.git`), is left alone. See [docs/skills.md](docs/skills.md) (ADR-135).

### Fixed

- **The Windows window drags by its title bar again.** In rein 2.5.0 the window could not be moved
  by its top row on Windows. The app relied on WebView2 to treat the top row as a title bar, and
  the installed WebView2 reads those page rules differently from what rein assumed, so most of
  the row ("rein" and the sidebar's top row among it) did nothing. A press on the top row now asks
  Windows itself to move the window, as Linux already did, so snapping to the edges and corners,
  shaking, double-click to maximize and dragging out of maximize work as on a native title bar,
  on a monitor left of or above the main one too. The move starts only from the press that asked
  for it, while it is still held, so a quick click on the top row never leaves the window
  following the pointer, and does not move the window from a button you press right after it.
  One case is left: if the app stalls for a moment just as you click, and within half a second
  you let go and press a button right beside the top row, the window can still move from that
  button's press (ADR-137 says when). The third press of a triple-click drags like the first (on macOS and
  Linux too). A finger on the top row moves the window too: the app follows the finger itself,
  because Windows' own window move follows only the mouse and a pen. The window ends where the
  finger lifts (or where it last moved, if Windows cancels the touch), keeps up when it crosses
  onto a monitor with another scale, and stops following the finger as soon as you press
  anything new: the mouse (even with another button held), a pen, or a finger after this one lifts, however long the finger was held. A finger drag does not snap
  to the edges or drag a maximized window out of maximize (a double tap restores it), and it is
  untested on a touch screen so far. A right-click on the top row opens the window's menu
  (Restore, Move, Size, Minimize, Maximize, Close) where you clicked; a keyboard context menu
  (Shift+F10) stays the app's own. A menu or tooltip opened over the top row keeps its clicks on
  every platform (ADR-137).
- **The macOS window drags again.** rein 2.5.0 could not be moved by its header on macOS: the
  request reached the app after the click had been handled, and the window system ignored it.
  The app now remembers each click itself, the page decides from what was under the click as it
  landed and names that click, and the window moves only from that click while it is held. An
  inactive window moves in one press from the empty corner around the traffic lights; elsewhere
  the first press on an inactive window only brings it forward. Nothing clickable sits in that
  corner on any screen, sidebar open or collapsed (Back on Add a computer starts after it, and
  the sidebar's search field starts below it), and a change of the system clock while you click
  never moves the window from the wrong click. A banner at the
  top of the main column (a new-device notice, the demo or connection banner) moves the window
  too, on every platform; its buttons still work (ADR-133).
- **The macOS traffic lights line up with the "rein" row.** They sat about 10 points too high and
  nearly touched "rein". The app now measures the window buttons on your Mac and centres them on
  the top row, keeps them there after leaving fullscreen, and keeps 90 px for them, as T3 Code
  does. Whatever banner is at the top of the main column is as tall as that row, so it lines up
  too.
- A `~` path typed while adding a project expands with that computer's home folder, not the first
  computer's.
- Choosing a computer in the hosts menu no longer closes the thread you are reading, and never
  moves an open draft to another computer's daemon with the first computer's folder. The chosen
  computer is in use at once (new chats and Add project use it) while the thread or draft stays
  open on its own computer.
- Adding a project from the new-thread chooser on another computer opens the draft on that
  computer, not on the one whose thread was open before; so does a finished clone's "Start a
  thread".
- With "Group by project" off, a project with no threads yet still shows in the sidebar and the
  phone's inbox.
- A project list that was on its way while you added, cloned or imported a project no longer
  hides the new project.
- Two repositories at the same path on one server name but different ports stay two projects,
  and a Windows folder groups with the same place under home on another computer.
- The Issues page and the IDE no longer treat another computer's selected thread as one of the
  front computer's.
- Add project lists the chosen computer's folders only, even if another computer answers late,
  and adds the folder to the computer it was listed on.
- A computer's projects are read again each time it reconnects, and again shortly after a failed
  read, so a project added while it was away shows up.
- A project you cloned or added shows in its repository's folder at once, and a new thread you
  start in a project from anywhere (the chooser, the start screen) makes that computer the
  project's next default.
- Start always sends the new thread to the computer its draft is on. Moving a draft to another
  computer while the hosts menu had chosen a third one no longer leaves the draft showing one
  computer's folder in front of another; if a draft moved under Start, nothing is sent and a
  message says so.
- A clone keeps to the computer it was started on: its reply, its progress, the project it adds
  and its "Added" message name that computer even when another came to the front meanwhile, and a
  clone that finishes on a computer in the background now updates that computer's projects.
- The computer you chose in the hosts menu stays the one new chats start on, even when a thread
  you started just before answers later.
- Two self-hosted repositories whose names differ only in case stay two projects; on GitHub,
  GitLab, Bitbucket and Codeberg the case of a repository's name still does not matter.
- Closing Add project brings back the thread it closed, even when the start screen had opened a
  draft underneath.
- A project with no threads yet can be collapsed in the sidebar and on the phone like any other.
- **The docs said rein-connect never decrypts skills.** It stores them encrypted at rest but opens
  them to hand them to your other computers; ADR-035 now says so.
- **On Windows, rein no longer mistakes its own copy of a skill with a script for your edit.**
  Windows files carry no executable bit, so such a folder read back as a new version that rein
  imported and sent to your other computers without the bit. rein now matches the folder to the
  version it holds, the bit aside.

### Upgrading rein-connect

- If you self-host, upgrade rein-connect to 2.6.0 for MCP server sync, instant skill updates and
  the account sync switch. Until then, skills sync every five minutes and each computer keeps
  its on/off changes until the updated relay is available.

## 2.5.0 — 2026-12-10

The desktop app loses its separate title bar and looks and moves like T3 Code. Agents can show
images in their replies, any image opens in a preview, and file paths in a reply open in rein.
Skills get one switch each, sync on their own and can be added from skills.sh. The phone now stays
signed in to rein-connect across restarts, threads routed through CLIProxyAPI keep rein's tools,
and the relay does less work per request.

### Added

- **Agents can show you images, and any image opens in a preview.** An agent that writes
  `![screenshot](/abs/path/shot.png)` (a Windows path or a `file://` URL works too) now shows the
  image in its reply. The daemon that ran the agent copies it into the attachment store, so it
  shows on the desktop, the phone and the web app, and stays after the agent deletes its temporary
  file. Only images the agent named in that thread are served, up to 20 MB; anything else shows its
  name and why. Clicking any image in a thread (yours or the agent's) opens rein's image viewer
  instead of the browser, and the viewer steps through every image in the message.
- **File references like T3 Code.** A link to a local path in an agent's reply, such as
  `[http.ts:42](/abs/path/http.ts:42)`, shows as the file's name and opens it in rein: the IDE at
  that line, the Preview tab for a page, the image viewer for an image. A file outside the
  thread's workspace copies its path instead. Every agent is now told how to do both, in Claude
  Code's system prompt and in the rein MCP hub's instructions. See
  [docs/thread-media.md](docs/thread-media.md) (ADR-128).
- **Add skills from skills.sh.** The Add dialog's first source takes `owner/repo`,
  `owner/repo@skill`, a GitHub link or a command copied from skills.sh, and runs the real
  `npx skills add` for you (or downloads with git when Node.js is missing).
- **Skills appear on their own.** A skill you install in a terminal, and a new version from
  `npx skills update` or a hand edit, are picked up within a minute and synced.
- **Duplicates.** The page names a skill a harness loads from more than one folder, shows each
  folder with its version, and keeps the one you choose; the others are set aside, never deleted.

### Changed

- **Faster CI and releases.** Rust tests run in three parallel jobs, UI tests in two shards, and
  the relay image caches its dependencies in their own layer, so a push no longer fills the
  10 GB Actions cache and evicts the release caches. Bundle builds skip the repeated `tsc` the
  `ui` job already runs, Android keeps a Gradle cache, the wasm check reuses its build cache, and
  signed iOS releases skip a throwaway simulator build. Eight tests that checked nothing were
  removed.
- **No separate title bar on the desktop.** As in T3 Code, the app's own header now reaches the
  top of the window, and the sidebar's top row or any header moves the window. On Windows that
  area is real title bar: drag, double-click, Aero snap and the right-click system menu all work,
  and resting on maximize opens the snap-layout menu. Windows and Linux get Windows-style
  minimize, maximize and close at the top right; on Linux there is no window shadow, and snapping
  depends on the window manager. On macOS the traffic lights sit inside the header row at the top
  left, and a double-click follows the System Settings choice (ADR-131).
- **Skills: one switch per skill.** The Skills page lists each skill once with a single on/off
  switch: on, every harness on the computer loads it exactly once; off, none does. Choosing
  harnesses one by one moved into the skill's details, which also say where each harness reads it
  from. rein now works with `npx skills`: it reuses the shared `~/.agents/skills` folder, gives
  Claude Code a link to it (a copy where links don't work), and no longer copies a skill into
  Codex, OpenCode and Antigravity folders that already read the shared one. Existing extra copies
  are folded on their own. See [docs/skills.md](docs/skills.md) (ADR-130).
- **Skills sync on their own.** There is no Sync now button: the daemon syncs a couple of seconds
  after a change, every few minutes, and after sign-in, backing off while the relay is
  unreachable. One quiet line says where it stands.
- **No header on each turn.** Replies in a thread no longer start with a "Claude Code on
  <computer> · 19:48" line. Fork from here moved next to Copy under the reply. While the agent works,
  the line under the reply just says what it is doing ("Thinking"), without the dot and "live".
- **rein-connect does less work per message and per request.** Signing in on each request takes
  one database query instead of four to six, and the machine list three instead of one plus four
  per machine. A web app connection left quiet sleeps until it has something to do instead of
  waking four times a second (ADR-132).

### Fixed

- **Settings search works, and names replace ids.** Settings search filters sections, MCP servers
  and skills as you type. Changes, Subagents, the IDE, Terminal and Usage show host names instead
  of ids, truncated rows show their full text on hover, and on the phone the Changes turn picker
  works and tapping a file previews its diff in place.
- **Several refreshes of the same sign-in at once can no longer tie up every database connection
  on the relay** until they all time out.
- **The phone stays signed in to rein-connect, as the same device.** The Android and iOS apps
  saved your session and device key but never read them back, so every cold start signed you out,
  and signing in again added the same phone to Devices a second time. They now read what they
  saved (ADR-100).
- **Threads routed through a CLIProxyAPI profile have rein's tools again.** The session was started
  without its MCP token, so Claude Code reported "Dynamic Client Registration rejected" and Codex,
  OpenCode and ACP agents quietly lost rein's tools. The proxy's settings are now added beside the
  token instead of replacing it, and Claude Code's log warns if a session ever starts without one.
- Turning a harness off for a skill installed with `npx skills` did nothing, and turning it back
  on failed.
- rein wrote its marker through Claude Code's link into the `npx skills` folder.
- Skills imported through a link said no harness used them.

## 2.4.0 — 2026-12-09

rein connects to every computer on your account at once, with their threads in one inbox. A Welcome
page gets a new computer ready, a headless one is set up with one command and approved from your
phone, and the phone app now takes interface fixes without waiting for store review. Threads work
like an inbox, the composer is the same everywhere, and running threads survive restarts. The
daemon no longer hangs on git, and the daemon, relay and app all use far less memory and CPU when
left running for days.

### Added

- **Every computer at once.** rein now connects to all your computers together: the desktop keeps
  its own daemon and every enabled computer on your account, and the phone and web app connect to
  every computer on the account by themselves, so nobody has to pick one. Their threads share one
  inbox, each row naming its computer, and a thread on another computer opens with no switch and
  no reload. Each computer shows its own state in the hosts menu and Settings → Hosts; a laptop
  that is usually asleep reads **asleep** instead of offline and never holds the app up. Remove a
  computer on just this device, and add it back, under Settings → Hosts. New threads start on the
  computer you last used while it is online. Replies, approvals, queued messages and the thread
  menu's extras always go to the thread's own computer, even after you open a thread on another.
  Computers in the background cost a sixth of the idle traffic of the one in front, stream the
  live text of only the threads you have open on them (none, usually), and never
  change the model lists, scheduled tasks or usage shown for the one in front. Settings and two
  rarely used dialogs now load when first opened, so the app starts with less code. See
  [docs/computers.md](docs/computers.md) (ADR-115).
- **A Welcome page that gets a new computer ready.** The first time the desktop app starts on a
  computer with no threads, it opens a page that installs Claude Code, Codex, OpenCode or
  Antigravity with each vendor's own installer (the exact command is shown, its output streams,
  Cancel stops it and everything it started, on Windows too, and rein finds the new CLI where the
  installer put it without a restart), and signs in to Claude Code and Codex in the app: open the sign-in page, then
  paste the code or enter the device code. **Set up all** does every agent. The same page links
  the phone app (a QR code to the latest release for Android; the web app for iPhone, which isn't
  in the App Store yet), signs this computer in to rein-connect so the phone finds it, and imports
  your existing projects. Open it again from Settings → General. A sign-in's link and code only
  reach the window that started it (or another admin window once that one closes or loses
  `admin`), never a device without `admin`; what a CLI printed as its sign-in failed shows only in
  admin windows. See [docs/welcome.md](docs/welcome.md).
- **Set up a headless computer with one command, and approve it from your phone.**
  `curl -fsSL https://rein.spwnd.dev/install.sh | sh` installs `reind` (checksum-checked, no
  `sudo`) and runs the new `reind up`, which signs the computer in to the hosted relay (or the one
  you name) and installs the background service. It prints a link and QR code: open it on any
  device signed in to your account, check the code, and approve. Any app can now approve a
  computer, not just the desktop.
- **Know when a new device signs in.** Your phone gets an alert and the apps show a notice with
  **Remove**. **Require approval for new devices** (Settings → Account & relay) makes a new device
  wait, showing a code, until you approve it from one you already use. While it waits it sees
  nothing of your account but its own code. A computer set up with `reind up` waits the same way:
  it prints its code and finishes once you approve it, and a desktop that waits makes its computer
  reachable as soon as you do. A computer approved by its code from your phone raises the same
  alert, and guessing codes is now limited per network address as well as per account.
- **Regenerate a thread's title.** **Regenerate title** in the thread menu or the palette asks the
  title model again; the title shimmers in the sidebar while it writes, and a rename you make
  meanwhile wins ([docs/thread-extras.md](docs/thread-extras.md), ADR-112).
- **Move a thread to another project, or turn a chat into a project.** The conversation moves and
  the next turn runs in the new folder with the conversation handed over; files stay where they
  were. **Undo** moves it back only to a project on the same computer. Its side chats and
  subagents move with it, including one asked as the move starts. Refused while a turn runs in the
  thread or in any of them, each time saying why. Only a project on the thread's own computer is a
  destination, and an imported or forked thread is grouped under its new project. A chat's folder
  can become a project in place and shows in the sidebar at once; a side chat or a chat on another
  host cannot, and a failed attempt leaves no stray project.
- **Side chats.** Send `/btw <question>` (or `/side`) to ask about a thread without adding to it.
  The answer appears in the right panel's **Side chat** tab, and **Add to chat** quotes it into the
  thread's composer. Side chats never clutter the sidebar or the palette's recent threads, stay
  listed after a reload or reconnect, and can be asked before the thread's transcript has loaded
  or right after a move or provider switch. Their answers never notify or count as unread; an
  approval or question in one does notify, shows its card in the Side chat tab, and opens there.
  Asking from another thread's menu opens that thread. In a desktop window too narrow for the
  panel, a side chat opens as its own screen, as on a phone, and still notifies while it isn't on
  screen. The Side chat tab follows your **Tool calls in chat** choice. `/btw` that cannot start a
  side chat stays in the box with a notice instead of reaching the agent, and a retry after a failed
  first send reuses the side chat it made, but the same question asked twice at once asks two.
- **Four ways to show tool calls.** **Settings → Chat → Tool calls in chat** offers Show all, Hide
  successful, Hide all and Zen (only your prompt and the final reply), with a per-thread choice in
  the thread header. The old on/off switch carries over.
- **Richer thread rows.** A row shows its linked pull request with its checks, and the providers a
  thread used before a switch as a small stack behind its harness logo. **Settings → Threads →
  Thread rows** chooses what line two shows.
- **The phone app updates its interface without a store update.** A fix to rein's screens no
  longer waits for App Store or Play review: the phone downloads a signed newer interface in the
  background and uses it from the next start, or at once with **Restart** in the "An update is
  ready" notice. Settings → About shows which interface is running and has **Check for updates**.
  An update that fails to start is rolled back on the next launch and never tried again. Native
  changes still come through the stores (ADR-120, [docs/mobile-ota.md](docs/mobile-ota.md)).
- **Running threads survive updates, crashes and reboots.** A turn rein cut short by a restart now
  continues on its own once rein is back, in the same conversation, where the agent can resume it
  (Claude Code, Codex, OpenCode, Antigravity, and ACP agents that can load a session). The others,
  and threads that were waiting on you, show **Continue** above the composer; for an agent that
  cannot resume, Continue sends it the thread so far. It continues exactly once whoever asks, a
  message queued behind the turn runs after it, and a turn that keeps getting cut short stops
  continuing on its own after three restarts. Turn it off for the machine under Settings → Threads
  → Restarts, or for one thread from its menu (**Continue after restarts**). Updating another
  machine no longer asks you to stop its running turns, and **Restart to update** says they pause
  and continue (ADR-117).
- **The new thread's box is the full composer.** `↵` starts the thread (or `⌘↵`, if Enter makes a
  new line in Settings → Chat), `@`, `/` and `#` work, `↑` recalls prompts from threads in the same
  folder, and pasted or dropped files attach. **Start in background** (`⌘⌥↵` / `Ctrl+Alt+Enter`)
  starts the thread without leaving the draft, which empties for the next task and keeps the
  project, host, harness, workspace mode and branch. A start the computer refuses comes back into
  the draft, or onto its stash if you already typed the next task.
- **Your harness's commands and skills in the `/` menu.** Claude Code's own commands (`/compact`,
  `/context`…), its custom commands and skills, Codex skills (`$name`) and an ACP agent's
  advertised commands are listed with their descriptions, filtered as you type, beside rein's own
  actions. A harness that reports none shows none.
- **Mention threads, projects, models and pull requests.** `@` now also finds threads, projects
  and models, and `#` finds the workspace's open pull requests. A thread or pull request becomes a
  chip above the box (hover it for its card); pasting a rein thread link or dragging a thread from
  the sidebar onto the composer does the same (the drop outline shows only on a composer that will
  take it). Chips stay with the draft and are sent as plain lines the agent can read, so a reply
  of chips alone can wait in the outbox while offline.
- **Prompt stash.** `⌘S` / `Ctrl+S` puts the draft (text, files and chips) aside; press it again in
  an empty composer to bring back the newest. Each draft keeps up to 20, so a second stash never
  replaces the first. If the browser's storage is full, the stash is kept for this window; the box
  only empties once the stash is safe.
- **Picker shortcuts.** Model `⌘⌥M`, reasoning effort `⌘⇧E`, and for a new thread branch `⌘⇧G`,
  local or new worktree `⌘⇧X` and host `⌘⌥⇧H`. All can be changed in Settings → Shortcuts.
- **Cmd/Ctrl+K finds any thread, and what was said in it.** The palette searched only the five
  most recent threads. It now searches every thread by title, branch, project, host and model,
  and, on an updated daemon, the text of every message and linked pull requests (`#123`). Words
  can come in any order, accents don't matter, and `"exact phrases"` go in quotes. When older
  messages remain unsearched, **Search older messages** continues. Recent searches show while the
  box is empty, and a match in a message opens the thread with find on the matching words
  (ADR-110).
- **Send and go to next.** In a thread with nothing running, `Cmd/Ctrl+Enter` sends and opens the
  next thread in the list, or a new draft after the last one. Settling the thread you have open
  (shortcut, menu, row action or palette) also moves on to the next thread. While a turn runs,
  `Cmd/Ctrl+Enter` still queues or steers as before. On a phone you stay on the thread.
- **Find in thread** (`Cmd/Ctrl+F`): searches every message, plan and tool call of the open thread,
  including parts scrolled away or folded. `Enter` and `Shift+Enter` step through matches.
- **Copy and quote replies.** Every message has a Copy button. Select text in a reply or plan and
  choose **Quote in composer** to reply to that part.
- **Quote replies on a phone.** Long-press to select part of a reply, adjust the handles, and
  **Quote in composer** appears under the selection, sized for a thumb (ADR-118).
- **Share a reply.** A finished turn's last reply has a Share button on the phone apps and in a
  browser on a phone or tablet. It opens the system share sheet with the reply's text.
- **A full-screen image viewer.** Images in a message open full screen: pinch or double-tap to
  zoom, swipe sideways through the message's images, swipe down to close. On a computer, a
  trackpad pinch or `Ctrl` + wheel zooms and the arrow keys move between images.
- **An iPhone widget and Live Activity** for the agents that need you and those working, with a
  tap to open the thread. They update while rein runs and grey out half an hour after it last did.
  The Live Activity is off until you turn on **Settings → Notifications → Show agents on the Lock
  Screen**. A release includes them once the owner has set up the App Group and the widget's App
  ID (docs/mobile-notifications.md).
- **Keyboard moves.** `Cmd/Ctrl+F6` and `Cmd/Ctrl+F7` move focus between the sidebar, the
  conversation, the composer and the right panel; `Cmd/Ctrl+Alt+←/→` go back and forward through
  the pages you visited; arrow keys move between sidebar rows without opening them;
  `Cmd/Ctrl+Alt+E` fills the window with the right panel (opening it if closed). All can be
  rebound in Settings → Shortcuts.
- **Files panel actions.** Each file has Copy path, Copy relative path and Download, and Markdown
  files open as a rendered preview.
- **Draw on an image before you send it.** Click an image in the composer's tray to mark it up
  with a pen, arrows, boxes and text, in a few calm colors, with undo and redo. Save swaps the
  attachment for the drawn-on PNG; the original stays with it until you send, so you can keep
  editing or restore it. A drawing too large to send keeps the editor open with your marks instead
  of breaking the attachment. Works with touch on the phone.
- **Dictate into the composer.** A microphone button (and `⌘⌥V` / `Ctrl+Alt+V`; `Esc` discards)
  puts what you say into the draft at the cursor. In a browser it can use the browser's own speech
  recognition; anywhere, the computer can transcribe it with an OpenAI-compatible text generator
  you pick in Settings → Voice, using the key it already stores, and it deletes the recording as
  soon as the text is back. Switching threads, or Esc, throws a recording away, releases the
  microphone and deletes anything already uploaded; a missing microphone or a recording that stops
  by itself says so instead of adding nothing. The button stays hidden until one of them works. The desktop and phone
  apps now ask for the microphone the first time you press it (ADR-111, [docs/voice.md](docs/voice.md)).

### Changed

- **A streaming reply no longer writes to disk on every word.** The daemon gathers streamed text
  for up to 50 ms and saves it in one go, keeps its database in write-ahead-log mode so a save
  does not wait for the disk, and rewrites a thread's row or sends its summary only when
  something in it changed. A reply streamed as 10,000 chunks now costs a handful of database
  commits instead of 10,000, and catching up after reconnecting no longer waits behind them.
  Text still arrives live and in order, word for word. Old thread summaries that a newer one
  replaced are cleared from the journal every ten minutes, so it stops growing by a row per
  event. Settled threads cost the daemon's 250 ms timer almost nothing, and the auto-resume check
  reads only live schedules (ADR-124).
- **An idle connection does far less work.** A phone or browser used to ping every path to a
  computer four times a second; now the path in use is pinged only after it has been quiet for a
  third of its timeout (any reply or acknowledgement counts), and a standby path every 3 s. An idle
  minute on a LAN with a relay standby is about 140 pings instead of 480, and failing over from a
  path that goes silent still takes under 2 s. The daemon's side and the native client sleep until
  their next retransmit, acknowledgement or timeout instead of waking every 25 ms, and the browser
  transport can read the same deadline (`next_deadline`). See [docs/transport.md](docs/transport.md)
  (ADR-127).
- **The relay keeps less and looks things up faster.** Refresh sessions and audit rows are indexed
  for the hourly sweep. Once the 30 s refresh grace has passed, a rotated refresh token's row is
  slimmed to what replay detection needs (its sealed successor, IP address and user agent are
  cleared) and goes when the token expires. The audit log keeps 90 days by default (`REIN_CONNECT_AUDIT_RETENTION_DAYS`,
  `0` still keeps it for good), and a routine token refresh no longer writes an audit row; a
  replayed token that revoked its session family does. Push de-duplication rows go after a month.
  Socket lookups by account and machine use indexes instead of walking every connection, and the
  proof replay cache and rate limiter are swept every 10 s with a hard cap instead of per request.
  The Postgres pool size (`REIN_CONNECT_DATABASE_MAX_CONNECTIONS`) and a 30 s statement timeout
  (`REIN_CONNECT_DATABASE_STATEMENT_TIMEOUT_SECS`) are configurable. See
  [docs/self-hosting.md](docs/self-hosting.md).
- **Computers back off a relay that keeps restarting.** A relay restart still brings every
  computer back within a few seconds (now spread over 5 s instead of 3 s), but a relay that is
  still starting counts as a failure and backs off, and a failed token refresh waits at least 5 s
  before the next try.
- **The app stays light when left open for days.** A hidden or minimised window folds live events
  every quarter second instead of saving them all for the moment you come back, and never holds
  more than a few hundred. Terminal output is no longer kept in memory by the attachment
  downloader, and what it does keep for a moment is capped and expires. Threads dropped from
  memory no longer stay alive through the saved copy's bookkeeping, and saving a streaming thread
  redacts only the turn that changed. The IDE keeps file contents for the four workspaces you used
  last (tabs and unsaved edits of the others stay). A secure connection with nothing moving wakes
  the page 4 times a second instead of 20, settings pages and the latency figure stop polling while
  hidden, the closed command palette no longer redraws while a reply streams, and a terminal closed
  while it was still opening is closed on the computer too (ADR-126).
- **Your phone stops downloading threads you are not looking at.** With a daemon from this release,
  the phone, the web app and the desktop receive the live text and tool calls only of the threads
  they hold open (the one on screen, recent ones and ones read ahead). Every other thread still
  updates its row, alerts and approvals, but its tokens stay on the computer, both live and when
  the phone catches up after sleep, so waking up no longer downloads another thread's whole turn
  or reloads every open thread. Reconnecting to the same running computer keeps the thread list
  instead of downloading it again; after the computer restarts, the list is read fresh. An older
  daemon keeps sending everything, as before ([docs/transport.md](docs/transport.md), ADR-114).
- **The iPhone app needs iOS 16.2 or later** (it was 16.0), the first release whose Live
  Activities can say when they are out of date. Every iPhone on iOS 16 can update to it for free.
- **Long threads and streaming replies stay fast.** Opening a long thread folds its history about
  18 times faster (a 400-turn thread: 1.1 s to 63 ms on a desktop), and a streamed token now
  redraws only the turn it lands in: the sidebar, the thread list and the other turns stay still.
  A long reply re-reads only its last paragraph as it grows (40 ms to 3 ms per update for a 15 KB
  reply), its code is coloured once it stops changing, and coloured code stays coloured when you
  scroll back to it. The editor, the terminal and the Usage page load the first time you open them,
  so the app starts with 23% less to load (1.1 MB to 844 KB compressed); while one loads it shows
  its outline, and if its code can't be fetched (offline, or rein updated while the window was
  open) it says so with Retry instead of leaving a blank window. Switching threads opens the next
  one at its end, and going back lands where you left it, on the same computer. The 16 most
  recently opened threads stay in memory, never dropping one that waits on you; older ones open
  from the copy saved on the device. CI now fails a change
  that makes any of this slower ([docs/performance.md](docs/performance.md), ADR-114).
- **The docs are current and have an index.** [docs/README.md](docs/README.md) lists every guide by
  what it is for. Point-in-time material whose work has shipped is gone: the UI review rounds, the
  UI audit and its screenshots (about 29 MB), the rejected editorial prototype, and the 2026-11-12
  research snapshots no code or doc relied on. `PRODUCT.md`, `DESIGN.md`, the root README and
  `docs/ux.md` no longer describe the old Working / Done / Settled tabs, single-key shortcuts or
  routes that are gone; `docs/ux.md` is a third of its old length, and its HTML preview,
  notification and composer sections moved to their own pages. CI now fails on a Markdown link to a
  missing file or heading (`scripts/check-doc-links.mjs`).
- **Threads open faster from your phone and the browser.** Opening a thread that lives on another
  computer sends about a fifth of the data it did: the daemon leaves out the copies of the thread's
  summary that made up most of the history (on a real thread, 2.6 MB in 11 round trips through
  rein-connect became 546 KB in 3). A thread saved on this device is drawn while the live copy
  loads, instead of first being read and then fetched. Pressing, focusing or hovering a thread
  starts loading it before it opens. Needs a daemon from this release; an older one still works,
  just without the smaller history.

### Fixed

- **Removing a device or signing out closes its live relay connections.** A revoked or
  signed-out device's open relay sockets used to stay up until they dropped on their own: it kept
  relaying on sessions it had open, and a removed computer kept sending alerts and showing online.
  They now close at once, the other end of each session hears that it ended, and the old token
  cannot reconnect (ADR-127).
- **The relay's hourly rate limits could reset early.** Once the limiter held many addresses, a
  sweep with a one-minute window wiped hourly counters (pairing, approvals) too. Each counter now
  expires by its own window.
- **Long-running processes no longer grow.** An account's push queue behind a slow push provider
  is bounded (group alerts merge), the MCP hub forgets a tool call whose request was dropped and
  keys calls by session, an MCP server can no longer make the hub buffer an unbounded line or
  response (32 MiB per message), and the desktop app's `shell.log` keeps one handle and rotates at
  512 KiB as it is written instead of growing for the whole session.
- **git and other helpers can no longer pile up or hold the daemon.** Every git the daemon runs,
  and `wsl.exe`, `kill` and `taskkill`, now has a deadline and is ended with everything it
  started, so a stuck repository no longer leaves processes behind. Opening a folder in the file
  tree waits at most 3 s for its git badges and then shows the folder without them, and it, the
  review panes and git status never hold other requests on the same connection. Settings'
  worktree list, git status and the file tree's badges run git once for a burst of requests
  instead of once each (ten Settings windows: 180 git down to 12), and reopening Settings with
  nothing changed runs none. Starting the daemon reads each project's branch from its git files
  once, instead of running three git per thread one after another (50 threads: 150 down to 0).
  Starting a thread reuses the agent CLI it found within the last minute instead of running
  `--version` again. Account limits are read in the background only while an app is connected,
  and once one connects after a while. An MCP server that fails to start 5 times in a row stays
  in **error** with its message instead of being restarted every 30 s forever; using it or
  changing its settings tries again (ADR-125).
- **The daemon lets go of what it no longer needs.** An agent (Claude Code, Codex, an ACP agent,
  OpenCode, Antigravity) used to keep running after its turn for every thread ever used; now one
  that sits idle for 10 minutes, or whose thread you settle, is shut down, and your next message
  resumes the same conversation in a new one (it may take a moment longer to start). An agent
  that is mid-turn, waiting on an approval, holding background work or a working subagent, or
  that cannot resume its conversation is never ended. Set `REIN_IDLE_SESSION_MINUTES` (`0` turns
  it off). Also: a workspace's file watcher stops when no window watches it any more and no longer
  watches `.git`, `node_modules` or a Rust `target` folder; pull-request checks stop being polled
  30 minutes after nobody looked at the PR (6 hours while checks still run) unless a connected app
  read it recently (then every 5 minutes), once it is merged or closed, or when its account is
  removed, and a PR whose reads fail no longer slows the others; a terminal whose
  window went away is closed after an hour with nobody viewing it (a minute once its shell
  exited); and turn snapshots for **Diff vs agent changes** and **Revert files too** are kept for
  each thread's last 100 turns and 30 days, so the data folder stops growing without bound. See
  [docs/rewind.md](docs/rewind.md) (ADR-123).
- **Settings → Voice opens again.** It was a blank page on every platform: the page read its
  list of generators in a way that made React redraw forever. Memory's project list had the same
  latent shape and is fixed too.
- **The phone fits a 360 px screen, with one button and field size.** On a phone every content
  button is now 34 px with 14 px text, a screen's one main action is 44 px, and text fields are
  16 px and 44 px tall, so iOS no longer zooms the page when a settings field takes focus (pinch
  zoom still works). Lines that ran out of room now wrap or give way instead of cutting words: the
  inbox row's branch gives way before the project and computer, the thread's "Needs approval"
  moves to a second line with its pull request instead of reading "Ne…", a pull request's meta
  line never starts with "·", the Skills banner wraps, and a snooze option shows "hours", not
  "h…". Issues gets a large title and one scrolling row of filters (Projects moves to the nav bar,
  no longer drawing over a filter). Lists of stats in Hosts & devices, Providers and Usage keep
  each column at one x, with Update, Connect, Revoke and the switch together on one line under
  them. A pull request and Approve a computer get a back button like other pushed screens,
  "Pair this phone" is full width, pushed screens share one title size, and the Failover switch,
  shortcut keys and "Other machines" rows line up with the rest. The desktop is unchanged
  (ADR-122).
- **A prompt sent after a recalled one is not offered again.** With an earlier prompt recalled
  with `↑`, opening a queued message to edit it and cancelling left the composer in recall mode,
  so sending the restored draft kept it in the box and storage, ready to be sent twice. Any change
  to the box other than `↑`/`↓` themselves now makes it the draft again.
- **Opening a thread on the phone no longer leaves a black screen.** If a thread failed to draw,
  the whole app disappeared and left the dark background. The thread screen now shows its header,
  what went wrong and **Retry**. A thread whose list had not been given a size yet also drew nothing
  until something resized it; it now draws its newest turns at once.
- **Reopening the desktop app keeps you signed in to rein-connect.** On Windows the saved session was
  larger than one Credential Manager entry holds, so it was never saved and every start was signed
  out. It is now split over several entries. On the phone, a secure-storage hiccup at start no
  longer wipes the device's key and session (which made it sign in again as a new device), and
  writes reach the disk before the app moves on. Only rein-connect refusing the session signs you
  out; a start with no network stays signed in. Browser tabs of the web app share one session
  instead of rotating it against each other.
- **One computer is one device, with a real name.** A PC signed in through the desktop app showed up
  twice in Devices (the app and the computer). It is now one row, "Includes the rein app", counted
  once. Devices are named after what they are: the computer's name ("STUDIO-PC"), the phone's
  model ("Pixel 9"), or the browser and system ("Chrome on Windows"), never "rein · Edge". Devices
  signed in under the old names get the new ones on their own within minutes, unless you renamed
  them. Removing a computer removes the rein app on it too; signing the app out on that computer
  still leaves the computer reachable.
- **Removing a device works from the phone and the browser.** It said to pair the device again,
  because it asked for a permission signed-in phones never get. Removing and renaming your
  account's devices is now something any app signed in to the account can do.
- **"Couldn't reach the daemon" on Windows.** The desktop app's daemon could stop answering a few
  minutes after it started: every `git` it ran hung before doing anything, dozens piled up, and the
  thread list timed out. The daemon reads the desktop app's control channel on its stdin, and on
  Windows a program that inherited that stdin waited forever behind the daemon's own read. Nothing
  the daemon starts shares its stdin any more; a `git` that runs out of time is ended along with
  the real `git.exe` that Git for Windows' launcher starts, and any still running when the daemon
  exits; and listing or clearing worktrees, saving their settings or reading a thread's git status
  no longer holds the thread list behind it. After updating, the stuck `git` processes go away
  when the app restarts the daemon; if any are left, they can be ended in Task Manager.
- **After an update the app always runs its own daemon.** A daemon left running by an earlier
  launch of the app (after a crash, or an update that could not stop it) kept being used, at its
  old version and without the app's control channel. Like T3 Code, the app now replaces it when it
  starts: at once when no turn runs, otherwise as soon as the last one finishes, or once it has
  stopped answering for a minute. A daemon from another install is left alone.
- **Smoother, calmer motion on desktop and phone.** One set of timings and one fast-start curve
  everywhere, and nothing makes you wait on an animation (ADR-102). Picking a thread, switching
  views and changing phone tabs happen at once instead of fading in. Phone sheets now rise when they
  open (several popped in), and no closing sheet, dialog, menu or picker swallows your next tap. The
  palette opens as quickly as a menu. Bars and tab indicators slide instead of animating their size, and the
  waiting-subagent dot no longer pulses forever.
- **No flash of the wrong theme.** When rein's theme differs from your system's, the app no longer
  paints the other one for a moment while it starts, and the phone's status bar matches it.
- **Nothing jumps as it loads.** On the phone, "Connecting to …" sits in the top bar, so the inbox
  no longer jumps up once the connection is made. On the desktop the linked-PR badge no longer
  pushes the thread's status and buttons sideways when it appears.
- **Taps feel native on the phone.** No grey box flashes over what you tap; buttons, rows and chips
  show a pressed state instead, and nothing you tap stays highlighted afterwards.
- **Connecting is faster when the app starts and when the phone comes back.** On start the app
  dials your last computer at once instead of waiting for rein-connect to list your machines first,
  which saved a round trip on every LAN or tailnet connect and up to 6 s when rein-connect was slow.
  A computer switched off on another device meanwhile is still left as soon as rein-connect says so.
  When the phone app (or a tab hidden for 10 s or more) comes back, a socket that died in the
  background is replaced after 150 ms instead of about 1.5 s: a new socket is opened beside it and
  whichever answers first carries on, with nothing sent twice (ADR-113).
- **The phone's Settings tab opens Settings.** On a phone the Settings and Hosts tabs both opened
  Hosts & devices, and no other Settings page could be reached. Settings now opens a grouped list
  of every Settings page, in the desktop sidebar's order, with MCP servers and Skills under Tools;
  Hosts & devices stays on its own tab. Each page opened from the list has a **‹ Settings** back
  control.
- **Thread rows show the harness as its logo.** Line 2 of a thread row spelled out the harness
  ("Claude Code"), which crowded the project and branch into ellipses. It now ends with the
  harness's logo in its own colours; hovering it, or a screen reader, still gives the name.

## 2.3.0 — 2026-12-07

rein runs in a browser. The relay serves the app at `/app/` (`https://rein.spwnd.dev/app/`): sign in
with your rein-connect account and use your computers from any browser, with the desktop's layout.
Signing in on the desktop now also signs in that computer, and every device signed in to the same
account reaches it without a pairing code, as in T3 Code.

### Added

- **rein in a browser.** A relay now serves the web app at `/app/` (`https://rein.spwnd.dev/app/`):
  sign in with your rein-connect account and your computers are listed; tap one to use it, with the
  desktop's layout, threads, terminal, files, diffs, source control, usage, memory, skills, MCP and
  settings. It can be installed like T3 Code's web app. Things a browser has no use for (tray,
  autostart, Quit, the app updater, "this computer", the relay chooser) are hidden, and with no
  computer it points at the downloads. It signs in only to the relay that serves it; a link for
  another relay says to open that relay's own `/app/`, and the demo switch opens the website's
  sandboxed demo. Notifications use the browser's, the tab title counts unread threads, and
  shortcuts that a browser keeps or uses for itself move: New thread is `Ctrl/⌘+Alt/⌥+Shift+N`,
  Pull requests `Ctrl/⌘+Alt/⌥+Shift+P`, Issues `Ctrl/⌘+Alt/⌥+Shift+X`, Reply `Ctrl/⌘+'`, Attach
  `Ctrl/⌘+Shift+'`, Subagents `Ctrl/⌘+\`, Terminal `Ctrl/⌘+Shift+.` and the right panel
  `Ctrl/⌘+Alt/⌥+Shift+B`. The website links **Open in browser** beside the downloads. Self-hosters:
  put `apps/web`'s build at `app/` in `REIN_CONNECT_WEB_DIR` and register
  `<relay URL>/app/auth/callback` with the identity provider; the relay accepts it on its own URLs
  (ADR-098).
- The relay sends a Content-Security-Policy with everything it serves from its web directory:
  a strict one for `/app/`, a sandbox for the website's demo at `/demo/`, so it runs on an opaque
  origin and can't reach the web app's sign-in, keys or settings, and `script-src 'self'` for the
  website. The policy follows the path the relay resolves, so an encoded spelling such as
  `/%61pp/` gets it too (ADR-098).

- **Signing in on the desktop also makes this computer reachable.** Your phone could not reach a
  computer whose desktop app was signed in: the app signed in only itself, and the computer needed
  `reind login` in a terminal. Now the desktop app signs its own computer in to the same account
  with no second browser trip: the daemon starts a sign-in and the app approves it with its own
  session. Settings → Hosts shows "Making this computer reachable…", then "Your devices signed in
  to this account can reach it."; if it fails, a short reason and **Make this computer reachable**. A computer
  signed in to another account or rein-connect is never moved without **Use this account** (or
  **Sign this computer in here** for another rein-connect), and a switch that fails leaves it
  where it was. A computer removed under Devices is signed in again. Once it is reachable, a
  **Pair a phone** link opens the pairing code. Signing the app out leaves the computer reachable. Needs a relay with the new
  `POST /v1/auth/device/approve` endpoint; with an older relay or daemon the app shows the
  `reind login` command as before (ADR-096).

- **Devices signed in to the same account connect without a code.** As in T3 Connect, a phone,
  desktop app or browser signed in to your rein-connect account lists that account's computers and
  connects with a tap: no QR code, typed code or code comparison. It works whichever signs in
  first, and a phone that signs in later reaches a running computer within seconds. These links
  can view, approve, use the terminal and files, but not administer the computer; a pairing you
  made keeps its own permissions. Signing a device out, or its sign-in expiring, drops its links:
  the computer stops admitting it when its sign-in runs out by its own clock, even if the relay
  never tells it. Switching the computer to another account, or signing it out, cuts off the old
  account's devices at once, over the LAN too; phones paired directly keep working. A QR or typed
  code still shows the code on both screens, including on an older phone.
  The trade-off: whoever controls your rein-connect account, or the relay, can now reach your
  computers; pair over
  LAN/Tailscale (`reind pair --direct`) to keep the relay out of it. Older relays, and computers
  running an older daemon, keep the code check. Relay operators: migration
  `0012_account_links.sql` adds the columns; each computer's links appear when its upgraded daemon
  connects (ADR-097).

### Changed

- The phone's empty "Add a computer" list now says to sign in to the rein desktop app on your
  computer with the same account, with `reind login` as the alternative.
- The phone's "Pair with … first" note, now shown only by relays without account links, points at
  the desktop app's Settings → Hosts & devices → Pair through relay, with `reind pair` for a
  computer without the app.
- The desktop's relay row reads "Your devices signed in to this account can reach it." and no
  longer offers **Pair a phone** when the relay links the account's devices.
- A daemon that is not signed in to rein-connect says so once in its log, and logs when it first
  becomes reachable.
- A phone that holds both a LAN pairing and an account link keeps its open session when one of the
  two goes, as long as the other still allows everything it was doing.

### Fixed

- A daemon could be sent an older device list after a newer change and widen a phone's permissions
  again, or let a revoked phone back in until the next list. rein-connect now sends each computer
  its devices through one ordered path, so the last list it gets is always current (ADR-097).

## 2.2.0 — 2026-12-07

The phone apps go to the stores. The iPhone app goes to TestFlight and the Android app to a Google
Play closed track, both under the new id `dev.spwnd.rein`, with a privacy policy, in-app account
deletion and a demo mode for reviewers. The phone now opens on your threads and adds a computer
through rein-connect or a QR code. Connections recover on their own: the relay, the daemon and the
apps notice a dead link, reconnect and pick up where they left off, and threads open at once from a
saved copy. Any rein can update your other machines, and Windows updates install silently.
Computers signed in to the hosted relay come online again, the Mac app is signed and notarised,
and Android release builds can receive alerts. The daemon protocol version is still 1, so 2.0 and
2.1 apps and daemons keep working with 2.2 ones; account deletion needs a 2.2 relay.

### Added

- **Cross-harness memory (Labs).** Settings → Labs → Memory, off by default. rein keeps short
  notes about you, each project (the same for every worktree and clone of a repository) and what
  worked, and hands the relevant ones to whichever harness runs the next turn: a note Claude Code
  saves reaches a Codex thread in the same project. Core notes go once per session (Claude Code
  takes them as its appended system prompt), matched notes with each prompt, inside budgets and a
  150 ms limit; the transcript keeps only what you typed. Agents get `memory_*` tools; notes about
  you, and changes to notes you wrote or pinned, wait for your review. A Memory page lists, searches
  and edits every note with its history, the thread footer shows what a turn received and why, and
  Settings → Memory holds budgets, per-project switches, retention, export and delete-all. Notes
  that look like credentials are refused (ADR-085 to ADR-088, docs/memory.md).

- **Update your other machines from here.** Settings → Hosts shows each machine's rein version,
  and a machine behind this app has an **Update** button; one that can't be updated from here says
  why (offline, no permission, update on that machine, and so on). **Update all**, in the Machines
  heading and in Settings → About, updates every other machine at once and this app last, because it
  restarts. If turns are running on a machine, rein asks before stopping them, and a no cancels
  all of it, this app's restart included. Each machine shows
  Downloading, Installing, Restarting and **Updated to** the new version once it is back, or why it
  failed with **Retry**. Works from the phone too. A desktop app is updated through the daemon it
  started; a standalone `reind` needs its service (`reind service install`) so it comes back after
  the update (ADR-095).

- **Merge models on the Usage page.** The same model reached through different routes
  (`claude-opus-5-5`, `cliproxy/claude-opus-5-5`, `opencode-go/claude-opus-5-5`) can be one row
  under By model: a row's menu has *Merge with…*, where you pick the models and name the row after
  one of them or a name of your own. A merged row says how many models it holds and can be renamed,
  unmerged, or have a model taken out; all of these, merging included, offer Undo. Merging is only a view:
  totals, tokens per second and first-token times stay exact, custom prices stay per model, and
  account limits are not merged. Merges are kept on the computer, so every device connected to it
  sees the same rows; an older daemon offers no merging (ADR-084).

- **Your threads are there before the connection is.** The phone app (and a desktop or browser
  paired to a computer through rein-connect or a direct pairing) keeps a bounded copy of each
  computer's thread list and recently opened threads, so it opens on your threads at once, offline
  too, marked as saved until the computer answers. Opening a saved thread shows the saved copy at
  once and reloads it whole from the computer as soon as it answers. The
  copy is kept per computer (never per address), leaves out tool output and anything that looks
  like a password, key or token, is at most 50 MB, and is deleted on sign-out, account deletion,
  when a computer or pairing is removed or replaced, and after 30 days (ADR-094).

- **Delete your rein account.** Settings → Account & relay → Delete account removes the account
  and everything rein-connect keeps for it (devices, pairings, alert registrations, usage, synced
  skills and the security log) once you type `DELETE`, and signs out every device. Your computers'
  own data and your OrbitID login are kept (ADR-068).
- **Demo mode.** Set the rein-connect server to `demo.example.com` (on a phone: Connect this phone
  → Use a rein-connect server) and the app runs on sample data, entirely on the device. Exit demo,
  Sign out or Delete account leaves it without a trace (ADR-069).
- **A privacy policy** at `PRIVACY.md`, written from what the code stores and sends.

### Changed

- **A reconnect after a long gap is cheap and never slows the computer.** The daemon no longer
  holds its write lock while it sends a reconnecting device the events it missed, so a slow phone
  cannot stall a running turn; live events wait behind the replay without being dropped or sent
  twice; and a gap over 2,000 events or 8 MiB is answered with "reload" instead of being replayed
  (an older app still gets the full replay) (ADR-094).
- **The computer's link to rein-connect recovers by itself.** The daemon now notices a dead relay
  socket within 30 seconds (a laptop that slept, a network that dropped it) and reconnects, with
  jittered backoff and a quick return after a relay restart. A slow device no longer ends other
  sessions, and the relay's backpressure errors no longer cut a session. `reind login` and
  `reind logout` take effect without restarting the daemon, a refused sign-in stops the retries
  until you sign in again, phone alerts raised while the link was down are sent when it comes back
  (the latest per thread, finished turns up to 2 minutes old and others up to 10, never to another
  account), and a network change reaches rein-connect within seconds. Settings → Remote shows the
  link in one row: connected since when, reconnecting and why, or how to sign in (ADR-090).

- **The relay notices dead connections and keeps sessions through slow moments.** rein-connect
  pings every relay socket every 15 s and drops one that has been silent for 45 s, so a computer
  that went to sleep shows offline within a minute instead of staying "online" forever. A phone or
  computer that falls behind no longer has its sessions cut: the relay holds up to 4 MiB for it,
  then drops data the encrypted session resends, without slowing anyone else's sessions; errors
  and closes still get through. Opening a session to a computer that is offline
  now fails at once instead of after 10 s. Two browser tabs signed in as the same device no longer
  push each other off the relay. Restarting or redeploying the relay closes sockets with a
  "restarting" code (1012) and drains for up to 10 s (set `stop_grace_period: 15s`), so apps and daemons reconnect within seconds
  without reporting an error. `/v1/machines` and presence updates say when a computer was last
  seen (`last_seen_at`) and since when it has been online (`online_since`). The frame size limit
  is now enforced (ADR-089, docs/self-hosting.md).
- **A dropped connection comes back without starting over.** When every path to a computer is
  lost (a phone in the background, a tunnel blip, Wi-Fi to cellular) the app keeps its session and
  quietly re-dials, first after a quarter second and then up to every 5 s, for up to two minutes;
  the computer keeps the session that long (it was 8 s). When a path comes back nothing is
  reloaded or replayed and a message sent meanwhile is delivered once. A relay path now tolerates
  a 4 s stall (Tailscale 3 s, direct 1.5 s; it was 1 s for all). If the computer no longer has the
  session, the app starts a new one at once instead of waiting for its retry. A computer whose
  daemon is not on the relay, a device signed out of rein-connect, and an unreachable
  rein-connect are now named as such instead of "no route", and an access token close to expiry
  is refreshed before the relay is dialed, without holding up a LAN connection. When rein-connect
  restarts, the relay path reconnects within 3 s, and a computer that moves to a new address is
  followed without reconnecting (ADR-091).

- **The app says why it can't reach your computer, and gets back by itself.** The banner on the
  desktop and the line under Inbox on the phone now name the problem: this device is offline, rein-connect
  can't be reached, *atlas* is offline (since 14:02, when rein-connect says), sign in again, *atlas*
  no longer accepts this device, and so on, with the one action that helps (Retry now, Sign in,
  Open settings) and **Details**: what to try, where the connection stopped (this device →
  rein-connect → atlas) and the facts to copy into a report. A drop that heals within a second shows
  nothing. The first retry comes after about 250 ms; bringing the app back, refocusing the window or
  the network returning retries at once, and checks a connection that only looks open with a quick
  request instead of trusting it; 15 s of silence replaces a dead connection. A computer going
  offline or coming back is shown as soon as rein-connect says so instead of at the next poll, and
  a computer coming back reconnects at once (ADR-092).
- **The phone app opens on home, like T3 Code's.** It no longer asks for a daemon URL and access
  token on every launch: a phone with a rein-connect computer reconnects in place, and one with
  nothing set up says **No computer connected** with **Add a computer**. That screen puts
  rein-connect first (pick a computer; none is picked for you), then a QR code, then a pasted link
  or typed code. The daemon URL form is now in debug builds only, under **Connect by URL**
  (ADR-083). Demo mode starts from Add a computer → Server → `demo.example.com`.

- **The phone app is `dev.spwnd.rein`.** It used to be `dev.rein.app`, which never shipped to a
  store. If you sideloaded a 2.0 or 2.1 Android APK, install the new app and pair again: Android
  treats a new id as a different app (ADR-067).
- **Releases publish the phone apps to the stores.** Repository variables decide where each build
  goes: a Google Play track (`REIN_PLAY_TRACK`), and the TestFlight groups plus whether to submit
  to Beta App Review (`REIN_TESTFLIGHT_GROUPS`, `REIN_TESTFLIGHT_EXTERNAL`). See
  `docs/release.md`.
- **The iPhone app asks for the camera and local network with a reason**, and ships a privacy
  manifest.

### Fixed

- **Windows updates no longer show the installer.** The usual install (`rein_…_x64-setup.exe`)
  now updates silently and rein starts again by itself. An MSI install still shows a progress bar,
  because it needs an administrator (ADR-095).
- **A reply sent while the connection drops is no longer lost or sent twice.** While the app is
  offline or reconnecting you can still write a reply in an open thread; it shows as *Waiting for
  connection* and is sent when the computer is back; a reload or a closed app before then
  brings it back as the same waiting reply. A reply cut off mid-send is sent again after the reconnect instead of turning into
  "Couldn't send the reply". Each reply carries an id the computer remembers with its answer, so a
  resend (even after the computer restarted) is recognised and never appears twice. Only a real
  refusal fails; a computer out of reach for two minutes leaves the reply as *Not sent* with
  **Retry** and **Discard**. An older computer never gets an automatic resend: a reply that may
  have reached it says *May have been delivered* with **Send again** (ADR-093).

- **Undoing a hide on the Usage page leaves alone what another device changed since.** If a model
  you hid was shown or hidden again elsewhere before you pressed Undo, the Undo does nothing and
  says so, instead of showing a model someone else just hid (ADR-084).

- **Tool calls look like T3 Code's.** A running call no longer uses the agent's thinking orb: its
  words carry a quiet sweep instead (under reduced motion they sit still and say "running"), and finished calls drop the check
  mark. Each row leads with an icon for the kind of tool and names it in words. Opening a call shows
  its input and output in place, in one compact well, instead of a modal (ADR-073).
- **A tool call's row never shows raw JSON.** Tools rein has no rule for, such as `ScheduleWakeup`
  or an MCP tool, read as their most telling field (a prompt, description, query or path) instead
  of `Schedule{"delaySeconds":1200,…`, and their names are no longer cut at nine letters.

- **Computers signed in to an `https` relay come online.** `reind` linked two TLS crypto providers
  and rustls refused to choose, so the relay connection panicked seconds after start and the
  computer never appeared online on rein.spwnd.dev. It now picks one at start-up.
- **macOS no longer calls the downloaded app damaged.** The Mac app is signed with a Developer ID
  certificate and notarised for both Apple silicon and Intel. A release that would sign without
  notarising now stops instead of shipping an app Gatekeeper refuses.
- **Android release builds can receive alerts.** They now include the Firebase config. Before
  this, every released Android app reported alerts as unavailable.
- **The App Store Connect key reaches Tauri and fastlane in the form each one reads**, so
  notarisation, iOS provisioning and TestFlight uploads work from CI.
- **Android builds no longer fail when Maven Central rate-limits CI**: Gradle resolves through
  Google's mirror of Maven Central first.

## 2.1.0 — 2026-12-04

A release for reading threads and tracking spend. Tool calls fold under one line between the
messages they came between, open in a modal, and can be hidden entirely. Usage and Limits update
live, and you can set your own model prices (cache reads and writes included) that reprice past
turns too. New threads start the way T3 Code starts them, with one model picker; harness updates
have Update all; and the desktop and phone apps both sign in with `rein://callback`. The daemon
protocol version is still 1, so 2.0 apps and daemons keep working with 2.1 ones; custom prices need
a 2.1 daemon.

### Added

- **Custom model prices that account for caching.** Usage → Activity has a Prices button (or click
  a model's cost) where you set dollars per million tokens for input and output, and optionally for
  cache reads and cache writes, like T3 Code: a blank cache rate costs the input rate and 0 is free.
  A custom price beats the built-in table and the cost a harness reports, applies to past turns as
  well as new ones, and the model is tagged "custom price". Clear it to go back to the built-in
  price. Reading prices needs read access; changing them needs admin.
- **Hide tool calls.** Settings → Chat → Show tool calls. Turned off, a thread shows only what the
  agent says.

### Changed

- **The desktop and phone apps always sign in with `rein://callback`.** The desktop app no longer
  listens on a local port (`127.0.0.1:47812`) for the sign-in to come back: like the phone, it opens
  the provider in your browser and the provider returns to `rein://callback`, which the OS hands to
  the running app. The phone no longer retries with `h4rn://callback` when a relay refuses
  `rein://callback`; update a 1.x relay instead (a 2.x relay accepts both), and make sure the
  provider lists `rein://callback`. The sign-in form stays
  usable while the browser is open, so an abandoned sign-in tab no longer locks it. Self-hosters:
  the provider and `REIN_CONNECT_OIDC_PROVIDERS` need `rein://callback` for the apps; keep
  `http://127.0.0.1:47812/auth/callback` listed until desktop apps up to 2.0.0 have updated.

### Fixed

- **Tool calls no longer bury the conversation.** A run of calls folds under one line ("3 tool calls
  · Read 2 · Search") that sits between the messages it came between, instead of every call piling
  up below the latest message. Clicking a call opens its input and output in a modal. Text the
  agent writes after a call is its own message, so sentences no longer run together.
- **The composer footer counts tokens, cost and speed while a turn runs**, instead of showing
  "0 tokens — est. — tok/s".
- **Usage updates live.** The Activity and Limits pages refresh when a turn finishes and every 30
  seconds while open, and the running turn's tokens and cost are added to the totals.
- **The By harness table names each harness**, sorts largest first and shows each row's share.
- **A spent weekly limit shows the shorter windows as spent too.** When Weekly has 0% left, the
  5-hour window shows 0% left with the weekly reset time, and says why.
- **Cache writes are counted** for Claude Code, ACP agents and OpenCode, and OpenCode's input
  tokens now include its cached tokens like every other harness.

## 2.0.0 — 2026-12-03

**h4rn is now rein.** Same app, new name: the desktop app, the `reind` daemon (was `h4rnd`), the
phone app, the `rein-connect` relay and its image and chart, the `rein://` links, the `REIN_*`
settings and the repository (`github.com/chark1es/rein`; the old URLs redirect). Everything you
set up with h4rn carries over on its own (ADR-066):

- **Desktop.** Updating from h4rn 1.3 installs rein in its place. On first start rein moves h4rn's
  settings, paired hosts, window layout and saved sign-ins (the app's folders, its web storage and
  its keychain entries) to the rein names, and keeps start-at-login if it was on. On Windows the
  MSI upgrades h4rn in place and the setup .exe removes h4rn after installing rein, keeping your
  data. On macOS the app stays where it was (`h4rn.app`), now named rein inside.
- **Daemons.** `h4rnd update` installs 2.0.0 (releases also ship the daemon under its old name).
  The daemon moves its data folder from `h4rn` to `rein` on start, unless an h4rn daemon is still
  using it; `H4RN_*` variables keep working, with a warning naming each one to rename.
  `reind service install` replaces the h4rn background service instead of running a second one.
- **Pairings, tokens and sessions** stay valid: the names that are part of signatures and stored
  tokens did not change, and a 2.0 app, daemon or relay works with 1.3 ones in either direction.
  `h4rn://` pairing links and QR codes still open. In a browser, signing out while rein is still
  moving h4rn's saved sign-in (on slow storage) stays signed out after a reload.
- **Clones, worktrees and branches** made under `~/h4rn` and `h4rn/` stay manageable; new ones use
  `~/rein` and `rein/`.
- **Relay.** No database change, and the compose files keep an h4rn deployment on its database
  with its `H4RN_*` variables as they are. Helm releases upgrade with
  `nameOverride=h4rn-connect` and the `h4rn` role and database. See "Upgrading an h4rn
  deployment" in docs/self-hosting.md. A relay moved to a new domain keeps the old one as an alias
  (`REIN_CONNECT_PUBLIC_BASE_URL_ALIASES`), so apps and daemons signed in on either domain keep
  working and can sign in. QR codes name the relay's main domain, and an app signed in on the old
  domain asks you to sign in on the new one before scanning; typing the short pairing code works
  from either.
- **Package managers.** Homebrew and winget see rein as a new package. Homebrew: run
  `brew uninstall --cask h4rn` (not `--zap`), then `brew install --cask rein`; the rein cask
  refuses to install beside h4rn. winget: the ID changed from `H4rn.h4rn` to `Rein.rein`;
  installing `Rein.rein` replaces the h4rn install in place (the MSI keeps h4rn's upgrade code).
- **Phone.** The phone app is a new app, `dev.rein.app`: install it and pair again. A 1.3 phone app
  cannot read rein's new `rein://` QR codes. A 2.0 relay sends alerts to both the 1.3 and the 2.0 iPhone
  app (each under its own APNs topic), and the 2.0 phone signs in through a 1.3 relay too.

### Added

- **Usage shows how much is left on each account.** An **Activity | Limits** switch in the Usage
  header (and under the phone title) opens Limits, which reads live and so drops the scope and
  range pickers. Each source gets a section: **This machine** for Codex and Claude Code running on
  their own sign-in (read from the CLI without sending a prompt), then one per CLIProxyAPI profile
  with the harnesses routed through it. Every account lists its plan and a meter per window (5-hour,
  weekly, per-model weekly, plugin credits such as "$12.40 of $20 left") with what is left and when
  it resets; amber at a quarter left, red at none. A credential cooling down says until when, Codex
  reset credits are counted, and a reading taken from the last proxied response rather than live
  says how old it is. API-key and gateway logins read "No plan limits", a disabled credential is
  listed without being probed, and a proxy without a working management key says so with a link to
  its settings. Both upstream CLIProxyAPI and the fork are read through the same management routes
  (falling back to v8 routes and to passive quota headers when a route is missing), and plugin
  quota comes from `quota/fetch`. Reads are cached for a minute; Refresh asks again. Recent limit
  hits and the reset history moved here from Activity (ADR-064).
- **Usage over time is a line chart, and a paused thread shows a slim strip.** The Activity
  chart draws one smooth line per harness or model over a faint wash, on one axis with four
  gridlines and the first, middle and last dates (as T3 Code's usage chart does). Hovering, or
  focusing it and using the arrow keys, shows a crosshair and a readout that follows the pointer
  with every series and their total; the table view is unchanged. A thread paused at a limit shows
  one compact strip above its composer ("Usage limit reached · Resumes at 21:54 · in 34m 59s" with
  Fail over…, Cancel auto-resume and Resume now) instead of the large card, and only in that
  thread, no longer on the Usage page.
- **Limits covers OpenCode Go, Antigravity and your other machines.** This machine now lists the
  OpenCode Go subscription (5-hour, weekly and monthly, read with the key OpenCode keeps) and the
  Antigravity account (each model family's 5-hour and weekly quota, such as "Gemini · 5-hour"; a
  saved sign-in that has expired says to run an Antigravity turn to renew it). Every machine signed
  in to Connect shares its accounts, so the view adds a section per other machine, and an account
  seen on several machines or proxies is shown once, with "Also on orion" beside it and when each
  machine last read it in its tooltip. A machine that has not shared for over 15 minutes says how
  old its reading is; signed out of Connect or unable to reach it, the view says it is showing this
  machine only. Each machine checks its accounts in the background every 5 minutes by default and
  the view updates as readings arrive; Settings → Auto-resume → **Check account limits** sets it to
  every minute, every 15 minutes or off (ADR-065).
- **New thread works like T3 Code's: choose a project, then type.** New thread (`⌘⇧N`, the
  sidebar, the palette) opens a searchable "New thread in…" list of your projects, most recently
  used first with the current thread's project leading, so `⌘⇧N`, `Enter` and typing is all it
  takes. A project's own New thread skips the list. The draft opens in the main view like T3's
  draft chat: the composer with the same compact harness, model, thinking and permission controls
  as a thread's, and under it a branch toolbar to run in the project's checkout (**Local**) or a
  **New worktree**. **Add project…** in the list opens Add project and carries on into the new
  thread in the project that add made (never one another device added meanwhile); a clone you send
  to the background offers **Start a thread** in its notification when it finishes instead of
  opening a draft unasked. The empty inbox lists
  your four most recent projects, No project and Add project as one-click ways into the same draft,
  replacing its separate Start a thread box.
- **Chats: threads without a project.** "No project" in the list starts a chat. The daemon gives
  each chat its own new, empty folder in the `chats` folder of the rein folder
  (`~/rein/chats/<name from your first message>` by default; it moves with **Cloned repositories**;
  a name Windows reserves, such as `con`, gets `-chat` added), chats sit together in a **Chats**
  group in the sidebar and the phone inbox (named in your language), and a chat has no worktree,
  branch or Git actions. A fork of a chat is a chat too. An agent set up to always run in its own
  folder can't start a chat; the chat draft shows it as unavailable and says why.
- **New worktrees can start from the remote's default branch.** **From origin** in the branch
  toolbar (on by default, remembered per device) fetches the remote's default branch (`origin/main`
  or whatever it is) and starts the new worktree's branch from the fresh commit, without tracking
  it, like T3 Code's `startFromOrigin`. It works with any git remote. When the repository has no
  remote or the remote cannot be reached, nothing is created and the draft offers to start from the
  local branch instead. A local thread never fetches, as in T3. A slow fetch is waited for
  rather than reported as a failure.
- **Repositories clone into one rein folder, `~/rein`, without asking where.** **Add project →
  Clone repository** takes a URL or `owner/repo` and clones it into `~/rein/<repository>`.
  **Advanced** picks another folder for one clone, and **Settings → Worktrees → Cloned
  repositories** moves the folder for good (projects already cloned stay where they are). When the
  folder already holds the same repository, rein adds it as a project instead of failing; when it
  holds something else, the clone goes into `<repository>-<owner>`. A folder a clone left
  half-done (rein quit or crashed) never counts as the repository, and quitting rein stops running
  clones and removes their partial folders without slowing the quit; a half-done folder rein left
  is cloned into again next time instead of moving aside. A repository name no platform can use as a folder
  (such as `CON`, or one ending in a dot) asks you to type a folder name, clone errors never show
  credentials from the URL, and Cancel answers at once.
- **Several CLIProxyAPI access keys per profile, chosen per harness.** A profile now keeps a list
  of labelled access keys instead of one, and each harness picks the key it sends, so Claude Code
  can use a key the proxy limits to Claude models while OpenCode uses a cheaper one. Settings →
  CLIProxyAPI lists the keys (rename, replace, remove, add), offers a key next to each harness's
  switch when there is more than one, and shows each key's own model list, since a CLIProxyAPI
  fork with `client-keys` lists different models per key. A harness's model picker, failover
  choices and context window come from its key's catalogue, and Test probes every key and names a
  rejected one by its label. An existing profile's key becomes one key labelled "Default" with
  the same stored secret, and older clients keep working: they see and change the first key.

### Changed

- **The composer's model and thinking controls are compact, like T3 Code's.** The one tall
  thread-settings panel is now three small controls in the composer's footer: the model, a gauge
  for the thinking level and Fast, and the permission mode. The model list is grouped by where the
  models come from, searchable by name or id, and takes a typed model id directly; the thinking
  menu lists Default and the model's levels (with only Fast to offer, the gauge stays visible and is
  named "Fast: Off" or "Fast"); the permission mode is one segmented row that names each mode and
  what it allows. `⌘⇧A` still opens the permission control.
- **Switching a thread's harness is one pick.** The header's harness control opens the same
  compact list, grouped by every other installed harness and configured agent; picking a model
  switches to it. The phone and the command palette show the same list in a sheet.
- **Closing the rein window keeps rein and your threads running.** Closing the window used to quit
  rein (unless Keep running in tray was on) and stop every running thread with it. Now the window
  hides to the tray when Keep running in tray is on, hides to the Dock on macOS, and is minimized on
  Windows and Linux; open rein again to bring it back. Quit from the tray menu, the macOS app menu
  (⌘Q), Ctrl+Q on Windows and Linux, or **Settings → General → Quit rein**. The settings row now
  says where the window goes.

### Fixed

- **Only installed harnesses can be picked.** New thread, Delegate and a scheduled task offered
  harnesses whose CLI isn't installed (New thread offered all of them until install detection had
  answered), and a configured agent whose command is missing could still be chosen. They now offer
  only what is installed. A missing agent shows as "not installed" and can't be picked. Start,
  Delegate and Save stay disabled, with the reason, until an installed harness is chosen. A
  scheduled task whose harness was uninstalled later keeps it, greyed out, so you can still edit
  the task. The host list (Hosts, Settings → Remote) also names only installed harnesses: the
  daemon checks at startup, waiting at most 10 seconds for a slow CLI, and updates the list
  whenever Settings → Harnesses checks again.
- **One draft makes one thread, whatever happens while it starts.** A slow start (a worktree that
  fetches first) could become two threads and two worktrees when the app stopped waiting for the
  answer, the connection dropped, or the draft was closed and opened again before the thread
  appeared. Each Start now carries its own start id, saved with the draft, and the server runs a
  start id once: asking again joins the start still running or returns the thread it already
  made, even after a server restart. Until it answers the draft says **Starting…**, and rein asks
  again on its own after a timeout or a reconnect. A start left over from before a reload is shown
  on the draft with its prompt, and Start checks on it before anything new is sent. A start that
  turns out to be a thread already in your list opens it with its history, and a slow start that
  finishes after you opened another project's draft leaves that draft and its attachments alone. A thread started on another device
  never takes the place of yours in the list.
- **A collapsed sidebar can always be brought back.** On the inbox, pull requests, issues, usage
  and settings, hiding the sidebar left no button to show it again, and ⌘B/Ctrl+B did nothing while
  a text field had focus. Those pages now keep Show sidebar and New thread in a slim rail on the
  left, like T3 Code's top-bar toggle, and the shortcut works while typing (the terminal keeps
  Ctrl+B).
- **Big clones work and show real progress, with Cancel.** A clone used to fail after 10 seconds in
  the app (the request timed out while git kept going on the host) and showed only a spinner. Clones
  now run in the background on the host: a progress bar shows git's stage, how much has arrived
  and how fast, and **Cancel clone** stops git and removes the half-cloned folder. Closing the
  dialog keeps the clone going in a notification with its own Cancel, and a dropped connection
  picks the clone up again. The fixed 15-minute limit is gone: a clone stops only when git makes
  no progress for 5 minutes. A half-finished clone rein left behind (it was quit mid-clone) is
  cleared by the next clone into that folder only while nothing but git's own files are in it and
  no clone is running there, so your files are never removed.

## 1.3.0 — 2026-12-01

A release for thread management and hosts. Threads are kept the way T3 Code keeps them: pinned,
active, snoozed and settled sections you can drag between, your own snooze options, and threads
that settle on their own when their pull request merges or closes. You can turn any host off for
your whole account, pick a reasoning effort wherever you pick a model, and updates download in the
background. The daemon protocol version is still 1; older clients keep working against a 1.3.0
daemon and say to update for the new thread features.

### Added

- **Threads settle when their pull request merges or closes, as in T3 Code.** When a thread's
  linked pull request merges or closes after your last message, the thread moves to Settled at the
  next sweep, even while your apps are closed. **Settings → Threads → Auto-settle → Settle threads
  whose pull request merged** turns this off for merges (it is on by default); a pull request closed
  after your last message still settles the thread while **Settle inactive threads** is on. A pull request you link after it already merged does not settle the
  thread, an open one leaves only inactivity to settle it, and a reopened one is noticed before
  anything settles, including one that is reopened and merged after a close that did not count. h4rn
  checks a linked pull request only while its thread could settle at all (no pin, no Never, nothing
  pending, no watch), at most every ten minutes, and backs off when the forge fails; a rate limit
  pauses every check on that account until the forge's wait is over. Pull
  request summaries now say when a pull request merged or closed (Bitbucket Cloud, which does not
  report it, uses the last update, capped at the first time h4rn saw the pull request end).

- **Pick a reasoning effort wherever you pick a model, ACP agents included.** The start screen's
  model menu now lists the chosen model's own effort levels and starts the thread with the one you
  pick. A configured ACP agent shows the levels it advertises (its `thought_level` option) in the
  New thread dialog and the composer, for the model those levels describe. A model whose CLI says
  it has no effort control offers none.

- **Drag threads to arrange them, as in T3 Code.** In the sidebar, drag a thread up into Pinned to
  pin it where you drop it (with no pins, drag it to the top edge), down into Active to unpin it,
  onto the Settled heading to settle it, or out of Snoozed or Settled to wake or un-settle it;
  within Pinned, and within Active while the Working section is off, dragging reorders. The
  dragged row says what the drop will do (Pin, Unpin, Settle, Un-settle or Wake), the other rows
  slide aside to show where it lands, the section under the pointer turns blue, and Escape
  cancels, as does switching away or the thread moving on another device; releasing outside the
  list drops nothing. With no pins, the top edge pins wherever the row was grabbed. A drop shows at
  once and is sent as one change, so if h4rn refuses it nothing is left half moved. Press a row's Settle,
  Un-settle or Wake button and drag up or down to do the same to every row in between; a range
  settle offers one Undo for all of them. **Move
  up** and **Move down** are in the thread menu. On the phone, a thread's menu opens **Arrange
  threads**: drag a handle to reorder, pin or unpin, drop on Settled to settle, or expand Snoozed
  or Settled to bring a thread back; each drop saves. Pinning or unpinning no longer scrolls the
  sidebar after the thread. Dragging is off while grouping by project or searching, and an older
  h4rn (including one with Pinned and Settled but not this) says to update it.

- **Choose your snooze options.** **Settings → Threads → Snooze options** lists what every snooze
  menu offers: durations (such as 3 hours) or times on a day (such as 9:00 PM tomorrow, or a
  weekday, meaning the next one after today), up to eight. The machine stores them, so every
  device, the phone menu, the command palette and ⌘⌥S (which takes the soonest one) use the same
  list. Menus show them soonest first, one per wake time, and hide a today option once its time
  has passed. **Snooze → Custom…** picks a date and time in your time zone, or a duration in
  minutes, hours or days that starts when you confirm; a time the clocks skip for daylight saving
  is refused.

- **Turn any host off, on every device at once.** Settings → Hosts & devices has a switch on
  each host, WSL distributions included. A host you turn off leaves the host menu, its online
  count and the host pickers; Settings still lists it as Disabled so you can turn it back on.
  Nothing connects to a machine whose main host is off: h4rn disconnects from it (after asking,
  if it is the one you are using), the relay refuses new sessions, and it is not resumed on the
  next start, even over the LAN and even when Connect can't be reached (h4rn then goes by the
  last switches it saw). Every open device's pickers follow a switch at once. Its phone alerts stop, and other machines stop sharing MCP servers and skills with
  it. The switch is saved on your Connect account, so the desktop app, the browser and the phone
  all agree. Self-hosters: upgrading the relay applies migration `0010_host_enabled.sql`.

### Fixed

- **Two daemons opening one older journal at the same time wait less for each other.** h4rn now
  adds a table's missing columns in one locked step instead of one step per column, so a daemon
  that starts while another is upgrading the same journal waits for the write lock a few times,
  not once per new column, and does not give up with "database is locked".

- **An ACP agent's effort levels stay current.** When switching an agent's model, mode or level
  changed which levels it offers, h4rn kept the old list, so the picker offered levels the agent
  then refused. h4rn now applies the agent's replies and announcements in the order it sent them,
  refreshes the thread's list after every switch, and clears a saved level the new model does not
  offer, so the next turn does not fail to start.

- **Windows paths no longer start with `\\?\`.** The Add project folder browser showed `\\?\C:\`
  and listed every folder with that prefix, and new projects were saved with it. Folder paths now
  read `C:\...`, projects saved earlier display without the prefix, and re-adding one of them
  finds the existing project instead of adding a duplicate. Cloning into such a folder failed
  with "could not create work tree dir"; it now works, and the preview joins the folder with `\`.

- **Updating h4rn no longer leaves the old daemon running.** On Windows the installer used to
  start while the bundled `h4rnd` kept running, so the binary could not be replaced and the
  relaunched app reconnected to the old daemon. The app now stops the daemon first (gracefully,
  then forced after a few seconds), checks that it really exited, and only then installs; if it
  could not stop it, the update waits and offers a retry. Quitting while the update hands off to
  the installer waits for it instead of cancelling it. A normal quit also stops the daemon
  gracefully instead of killing it, and never takes more than a few seconds. Quitting stops the
  daemon before h4rn lets another copy start, so reopening it right away no longer starts a second
  copy beside the old daemon, and a daemon that cannot start at once is tried again a few times.
  If an install fails, the daemon starts again and the app keeps working.

- **A removed device can sign in again.** After a device was revoked, every later OrbitID sign-in
  on it failed with "device was revoked; register a new key". The app and the daemon now replace
  their sign-in key when connect revokes it, connect refuses a revoked key before the provider
  page instead of after it, and a device removed from elsewhere is signed out with a clear message.
  The daemon keeps its Noise key, so devices paired with it directly keep working.

### Changed

- **Threads are managed the way T3 Code manages them.** Settling, pins and list order are now
  remembered by the daemon instead of worked out from a clock each time you look. A pin lasts
  until you unpin it, even across new turns and restarts, and a pinned thread never settles by
  itself. Threads settle on their own after **7 days** without activity (was 24 hours), dated to
  when they went quiet; the daemon can be set to 1 to 90 days or Never, and to keep threads with
  a pull request. A thread waiting on a watched pull request or a subagent that is still
  working stays in Working (unless its own run failed or hit a token or turn limit, which shows
  as needing you), keeps its worktree from being cleared, and settles promptly once that work
  ends. A settled thread no longer starts a pull-request watch, and changing the auto-settle
  setting or starting a watch can no longer be undone by a settle that was already being
  written. Settling now waits while a
  turn runs, an approval or question is open, or a message you typed is queued; it cancels
  queued automatic runs and stops that thread's pull-request watches as well as its guest link.
  A snooze is no longer cleared when a hand is raised: the thread shows up for the hand and goes
  back to snoozed afterwards. Only a message you type or an answered question ends a snooze;
  scheduled runs and pull-request wakes do not. New threads start in Active rather than
  Working, imported conversations arrive settled, forks arrive active, and a thread counts as
  unread until you open it. Threads you had already put away stay settled after the upgrade, and
  an existing pin becomes a lasting one; if the upgrade has to finish on a later start, it still
  judges each thread as it was at the first attempt and leaves alone any thread you have already
  moved since. Downgrading the daemon afterwards is not supported.

- **The thread list has T3 Code's sections instead of the Working / Done / Settled tabs.** The
  sidebar and the phone inbox are one list: pinned threads first, then active ones, with
  Working, Snoozed and Settled folded away at the bottom (closed by default; each remembers
  whether you opened it on that device). New and un-settled threads land on top, threads you
  are waiting on sit in Working until they come back to you, and Settled shows its newest
  threads with "Show more". A finished turn you have not seen yet shows the blue dot until you
  open the thread. Every thread's menu, its header and the command palette offer Pin, Settle or
  Un-settle, Snooze (in 1 or 3 hours, this evening, tomorrow morning or next week) or Wake, and
  "Auto-settle behavior" (Never or Follow settings). Snooze is greyed out when h4rn would refuse
  it, such as just after you queue a message, and a row offers no Settle button h4rn could not
  honour, such as while a turn runs or a typed message waits. A snoozed thread comes back the moment its time is up. Next and
  Previous thread skip rows you cannot see, and a closed section or project
  folder still shows the thread you have open (but not, once you go back to the inbox, the one
  you last had open). Settling a thread whose snooze has woken marks what finished while it
  slept as seen. Unpinning, settling and snoozing show Undo
  for five seconds, and ⌘Z / Ctrl+Z undoes the latest one until you type or paste something;
  undoing a settle puts the thread back exactly where it was. Acknowledge, Keep in Working and Reopen are gone: ⌘⇧S settles or
  un-settles, ⌘⌥P pins or unpins, and the ⌘1–3 tab shortcuts are removed. **Settings → Threads**
  now has the daemon's Auto-settle rules (1 to 90 days or never, keep threads with a pull
  request; settling on a merge is shown as not available yet) and, for this device, the Working
  section and a confirmation before unpinning. **Settings → Labs → Group threads by project**
  brings back project folders for those who prefer them; a project you added keeps its folder
  and "New thread here" even when its only thread is pinned or settled, on the phone too, and
  says "No active threads" rather than "No threads yet" when it has threads elsewhere. A notification for a finished turn now
  follows the thread stopping work, so a pinned thread that finishes notifies too. Connected to
  an older h4rn, the list still works from its tabs and says to update h4rn for the rest; Undo
  puts a settled thread back in the tab it came from, and rows say Done rather than an Unread
  that opening the thread could not clear (and a Done thread no longer counts as needing you).

- **Updates download in the background and wait for you.** A new release downloads on its own; a
  small capsule at the bottom of the sidebar shows the progress and then offers "Restart to
  update", with the release notes one click away. A toast says when the download is ready. Nothing
  installs until you choose to restart, and h4rn asks first when turns are running on this
  computer, or when it can't tell (another machine is on screen). Before
  restarting it checks for an even newer release. If an update didn't install, the app says so from
  the moment it starts and offers a retry. A download that receives nothing for a minute fails and can be retried. Checks
  run 15 seconds after launch and then every 4 hours.

## 1.2.1 — 2026-11-29

A fix release for model selection and Settings. Model lists come from each harness and appear
instantly, and the Settings pages line up and show what they are doing. The daemon protocol
version is still 1, and 1.2.0 clients keep working against a 1.2.1 daemon.

### Fixed

- **Models come from the harnesses, cached and instant.** The daemon asks every installed harness
  (Claude Code, Codex, OpenCode, Antigravity and configured ACP agents) for its models at startup,
  in parallel, and saves the lists to disk. Pickers no longer wait up to 12 s each time they open,
  and a Refresh control probes again on demand. The hard-coded model table is gone.
- **Every model picker starts on the harness's own Default,** labelled with the model it resolves
  to. Default passes no model, so your harness config applies. Proxy-routed harnesses start on the
  proxy catalogue's first model, and the proxy toggle's separate "Default model" setting is
  removed.
- **Settings pages line up.** They share one wider column. Switches, values and buttons sit at the
  right edge. Narrow windows and phones get a stacked layout with tables shown as cards.
- **Refresh, save and rename show progress.** Refresh buttons spin and confirm success. Worktrees,
  Source control, Threads and Auto-resume share one Reset/Save bar. Renaming a device keeps the
  row stable and handles a name that is too long.
- **Device-code sign-in shows a QR code** with an expiry countdown, and Cancel now actually stops
  polling, so a late approval can no longer sign the device in.
- **The OrbitID authorize URL no longer requests `openid` twice.**

## 1.2.0 — 2026-11-28

A release for the clients. The interface is rebuilt on one shared component set for desktop, web
and the phone apps, so it is calmer and lined up, with full keyboard support. OrbitID sign-in
works in the desktop and phone apps again. The daemon protocol version is still 1, and the daemon
and relay are unchanged apart from the version.

### Changed

- **One shared component set.** Dialogs, menus, selects, the command palette, tooltips, tabs,
  segmented controls, switches, checkboxes, the file tree, the toolbar and resizable panels share
  one implementation on UI SDK, styled after shadcn on the Quiet native palette. Radix and `cmdk`
  are gone.
- **Calmer, aligned layout.**
  - Foundations: one type scale (12/13/14/16/20/24), a 4 px spacing scale, one radius set and one
    popup and one modal shadow.
  - Motion: 120/180/240 ms animations with faster exits, and reduced motion is respected.
  - Hit areas: at least 32 px on desktop and 44 px on a phone.
  - Alignment: icons, labels, shortcuts, right-hand meta and table columns share column edges;
    the thread, panel and page headers share one height; phone screens use a 16 px gutter.
- **Dialogs** share one layout with the primary action on the right, trap and return focus, and
  open as bottom sheets on a phone.
- **Menus** reserve an icon column, show shortcuts from the real key bindings, support typeahead
  and stay inside the window. Row actions open from the keyboard with Shift+F10 or the menu key.
- **Toasts** sit bottom-right on desktop, clear of the composer, and top-center on a phone.
  Identical toasts no longer stack, and errors stay up for 8 seconds.
- **Truncated text** shows the full value in a tooltip, and icon buttons show their label and
  shortcut after a short delay (never on touch).
- **The thread header keeps the full host / harness / model / branch path where it fits.** In a
  narrow header, the status word, the PR chip and Stop collapse to icons before the path is cut.
- **Revoke, Sign out and Disconnect ask in a confirm dialog** instead of inline.
- **On Done rows,** Acknowledge shows on hover or keyboard focus, and Resume moved into the row
  menu.

### Fixed

- **OrbitID sign-in buttons work in the desktop and phone apps.** The app's content security
  policy blocked WebAssembly, so loading the device identity failed before sign-in started, and
  the compact form hid the error. WebAssembly is allowed and sign-in errors always show.
- **Harness models are discovered from the installed CLIs,** and quick start picks a harness that
  is available on the chosen host.
- **Harness update logs collapse** in Settings → Harnesses.
- **The ACP empty-state icon lines up** with its text.

## 1.1.0 — 2026-11-26

A feature release. The interface and phone alerts now come in Simplified Chinese, Spanish and
Japanese as well as English. Threads can be rewound by editing an earlier prompt, forked, switched
to another harness, run in their own git worktree, shared through a guest link and scheduled.
Claude Code and Codex conversations can be imported. Android shows running agents as Live Updates,
and both phone apps get agent alerts. Forges add Bitbucket Cloud and Azure DevOps, with issues
from every forge and Linear. The daemon can run as a service and update itself. The daemon
protocol version is still 1.

### Added

- **Settings in Chinese, Spanish and Japanese.** Settings → Appearance →
  Language picks System, English, 简体中文, Español or 日本語 for this device and
  applies at once. Every Settings page is translated, including shortcut
  names, Connect sign-in progress and lists of names; other areas follow one
  at a time (see `docs/i18n.md`, which also holds the shared glossary).
- **The sidebar and thread list in Chinese, Spanish and Japanese.** The
  Working / Done / Settled tabs, project folders and their menus, thread rows,
  Snoozed, the hosts menu, the footer and their empty states, toasts and
  screen-reader labels follow the Language choice. Ages ("5m"), counts and
  times use the language's own formats, and a snoozed thread now says how long
  until it wakes instead of "now". The phone's thread list is translated too.
- **The composer in Chinese, Spanish and Japanese.** The reply box, the
  model, permission, effort and Fast picker, attachments and their errors, the
  `/` and `@` menus, the queued messages under the composer and the send and
  queue toasts follow the Language choice. A snooze with under a minute left
  now reads "wakes soon", and the sidebar's host and thread counts use the
  language's number format.
- **The pull requests and issues pages in Chinese, Spanish and Japanese.**
  Lists, filters, empty states, the pull request detail and the issue pane,
  the open-PR and comment forms, state, checks and review chips, the linked
  items badge with its watch and unlink actions, and the Link pull request
  dialog follow the Language choice; titles, bodies, labels and branch names
  stay as the forge sends them. On a phone, a pull request's chips wrap to a
  second line instead of running off the screen, and the Issues header wraps
  instead of pushing Projects out of reach. Ages in a sentence are written
  out in the language ("3 時間前", "hace 3 horas") rather than "3h前".
- **The command palette in Chinese, Spanish and Japanese.** Every row, group,
  the search field and the footer follow the Language choice, and a command
  has one name everywhere: the palette, Settings → Shortcuts and the Keyboard
  shortcuts dialog. Search matches the translated name and the English one, so
  English muscle memory keeps working; Spanish search ignores accents. Keycaps
  stay the same in every language. In English, palette rows that run a
  shortcut now use that shortcut's name (for example "Show Working" instead of
  "Go to Working", "Settle thread" instead of "Settle now").
- **The thread view in Chinese, Spanish and Japanese.** The thread header and
  its menu, the harness switch, messages' timestamps and actions, tool cards,
  approval and guest request cards, plans, usage-limit and failure notices,
  the Changes, Subagents and terminal panels, and the agent status orb's label
  follow the Language choice; agent output, tool output, file names and diffs
  stay as written. Token counts, costs and durations use the language's own
  formats, and palette rows that open a dialog now end in "…".
- **The usage page in Chinese, Spanish and Japanese.** The page, its chart,
  tables, limits and reset history, the auto-resume cards and the usage footer
  under the composer follow the Language choice. Token counts, costs,
  percentages, durations and dates use the language's own formats (the footer
  now writes tokens like the receipt, "12.4K"; Chinese and Japanese durations
  read "2分05秒" with no stray spaces; costs keep a plain "$" in every
  language). A limit whose reset time has passed says "Resets now". Model ids,
  harness names and provider messages stay as sent.
- **Phone pairing and the phone tab bar in Chinese, Spanish and Japanese.**
  The pairing screen, its code check, the scopes it shows, pairing errors and
  the "Paired with" toast follow the Language choice, and the tab bar uses the
  sidebar's name for each place. Pairing codes, host names and URLs stay as
  they are. Settings → Devices no longer shows a raw key such as
  `devices.scopes.approve.sub` under a scope that has no second line. The
  hosts pane says when an offline host was last seen as a whole phrase in
  each language ("last seen 3 hours ago", "最終確認：3 時間前"), the code check
  says plainly what a match and a mismatch mean, and the errors for a host
  with no published key or a shell that cannot open a sign-in window are
  translated. Japanese and Chinese no longer put a space after 。 between
  two sentences in Settings → Worktrees.
- **The connection banner, toasts and client errors in Chinese, Spanish and
  Japanese.** The offline and reconnecting banner, the toast list, the
  inbox's Start a thread box, the phone's IDE notice, the thread action
  failures ("Settling failed on atlas."), the MCP, skills, guest, import and
  update failure toasts, and the errors the client writes itself (not
  connected, timed out, the connection closed) follow the Language choice.
  An error already on screen, such as a pairing, sign-in or guest-link error
  or the banner's reason, switches language with the rest of the page, and
  the list of files a rewind left alone reads the same in its dialog and its
  toast. The daemon's and the relay's own error text is shown as sent.
- **Dialogs and confirmations in Chinese, Spanish and Japanese.** New thread,
  rename, edit from here (rewind), the branch and pull request dialogs, Share
  with guest, Delegate a subagent, Add project and its import pane, and the
  MCP server and skill dialogs follow the Language choice, as do every
  confirmation's Cancel and every dialog's close button. Thread titles,
  branches, paths, commit messages, server and skill names and the daemon's
  own errors are shown as they are; a guest link's expiry, sizes and dates use
  the language's own formats.
- **The MCP servers and Skills pages in Chinese, Spanish and Japanese.** Both
  pages, the conflict and sync banners, server health in the Settings sidebar
  and the shared tool approval card follow the Language choice. A failed list
  now names the request in the current language and relabels when you switch,
  instead of keeping the words it failed in. Server, tool and skill names,
  commands, URLs and what the daemon or registry wrote are shown as sent;
  counts and times use the language's own formats.
- **The IDE, the Files tab and the HTML preview in Chinese, Spanish and
  Japanese.** The editor's tabs, status bar and save and conflict dialogs,
  the diff pane with its source picker, file list and review comments, the
  search panel, the panel's file tree and the preview's notices and failures
  follow the Language choice. File contents, paths, diffs, search results,
  commit subjects and the previewed page are shown as they are; counts, line
  numbers and file sizes use the language's own numbers. A review comment
  added to the draft keeps its English framing, since it is written for the
  agent.
- **The whole interface follows the Language choice.** The last English
  corners are translated: the desktop update notice and its download
  progress, system notifications, the phone's first-launch connect screen,
  attachment download errors, the Labs rewind switch, the ACP harness name and
  the "or press" hint under empty states. A check now reads every UI file, not
  an opt-in list, so new English text fails the tests unless it is demo data
  or code (see `docs/i18n.md`). A half pairing link pasted on the phone now
  says to copy the whole link from the host again.
- **Android phone alerts in Chinese, Spanish and Japanese.** The Android app
  now words each alert in the phone's language: a finished, failed or waiting
  thread, a group's "N agents need attention", the Live Update line and the
  notification channel's name. Connect sends the raw thread titles alongside
  its English words, so an older app or an older relay still shows readable
  English.
- **iPhone alerts in Chinese, Spanish and Japanese.** A Notification Service
  Extension words each iOS alert in the phone's language, with the same words
  as Android, and Connect sends it the project and thread titles Android
  already gets. An app without the extension, or an extension that runs out of
  time, still shows Connect's English. Run `scripts/mobile-ios-notifications.sh`
  after `tauri ios init`; a signed build needs an App ID and profile for
  `dev.h4rn.app.notifications` (see `docs/mobile-notifications.md`).
- **Android Live Updates show a running agent.** A separate switch under
  Settings → Notifications → Phone alerts shows each running thread as an
  ongoing notification with its project and whether it is working, waiting for
  an approval or asking a question, and goes back to working once the hand is
  answered. The finish, failure or limit alert replaces
  it; the daemon publishes the new `working` state once per turn start, and iOS
  is not offered the switch because it needs an ActivityKit widget extension.
  An entry left by a Stop, a grouped finish or a turn that ended while the app
  was closed goes away once the app is open and has that machine's thread list;
  an entry for a thread on another machine is left alone. A queued
  turn's entry is never replaced by the previous turn's finish, and the thread
  on screen loses its entry when you return to the app. Android 16 promotes the
  entry when the app has the promoted-notification permission and you allow
  it. The switch needs Device notifications on, and the phone app at 1.0.2 or
  later: older builds are never sent the `working` state, so a 1.0.1 phone
  app gets no Live Updates until it is updated to 1.1.0. Connect sends each account's notifications from
  its own queue, so a slow push provider never holds up the relay, a finish
  never arrives ahead of its own turn's start, and one failed delivery does not
  stop the rest. With the switch off, a new turn never clears the thread's
  unread Finished, Failed or limit alert.
- **Edit an earlier prompt to rewind a thread.** Every turn's first sent
  message has an **Edit from here** action; a message steered into a running
  turn cannot be edited on its own, because that would also remove the message
  before it. The message and everything after it leave the
  active thread and the harness's own history, and the prompt and its
  attachments return to the composer above any unsent draft. Codex and Claude
  Code truncate their provider conversation natively (`thread/revert` and
  `--resume-session-at`); OpenCode, Antigravity and configured ACP agents start
  a fresh session with a bounded handoff of the kept history, and the dialog
  says which one the selected message will really use; a refused native
  boundary falls back to the handoff and says so. A native boundary is the
  edited prompt's own, recorded in the provider session the thread still
  resumes; an older prompt with none, or one from an abandoned session, uses
  the handoff. Claude Code names the last kept chain entry, so a kept turn that
  wrote no reply (stopped, or failed first) still stays in the provider
  conversation. **Revert files too** is a
  Labs feature, off by default (Settings → Labs → **Rewind files with Edit from
  here**): while it is off the dialog hides it, the thread row reports it
  unavailable, and the daemon refuses it. When turned on, it puts a thread's own
  linked worktree back to the checkpoint from before the message; it is offered
  only there and only when the removed turns have a complete checkpoint (the
  whole tracked worktree, so a shell command's edits are covered), warns that it
  also undoes the person's own later edits, and is refused when another thread
  or agent session shares the directory (finished subagents with nothing queued
  or pending do not block it). It restores exactly what git could see then:
  ignored files and folders are never written, recreated or removed, and the
  dialog and answer name the ignored paths the turn touched that stayed as they
  were. Bytes go in and out raw, so a CRLF file or one under a filter attribute
  comes back exactly as it was, and a recreated private file keeps its bits. A
  checkpoint with more than 10,000 ignored paths is incomplete and refuses the
  restore with that reason. Checkpoints
  are only captured while the switch
  is on, so a turn sent while it was off only rewinds its conversation. A
  rewind is refused while a turn runs, a message is
  queued or parked, a message's delivery is uncertain (resend or discard it
  first; an uncertain promoted prompt becomes that visible row as soon as its
  turn settles), an approval is pending or an automatic resume is armed; a
  cancelled resume no longer blocks it. Prompts and cuts are read in journal
  order, a queued message joins the transcript under the turn that runs it, and
  native boundaries name what Claude Code or Codex really recorded. One durable event
  records the cut, a durable restore journal ties the files to that commit, and
  an interrupted restore is finished or rolled back at the next startup; a
  failed file restore leaves the conversation unchanged. See
  [docs/rewind.md](docs/rewind.md) and ADR-050.
- **Android can alert you when an agent finishes, fails, needs approval, asks a question or stops
  at a limit.** Alerts go through Connect and are off by default behind two switches: the machine's
  Settings → Notifications switch, and Device notifications on the phone. The daemon publishes only
  a thread id, its title, the project name, one of five states, a transition id and a timestamp,
  never message text, tool output, file paths or credentials. Each transition has its own identity,
  so a replayed frame is not sent twice while a thread's second completion or second approval still
  alerts. A turn you stopped yourself does not alert, and a usage or turn limit that will not resume
  by itself asks you to come back. Connect groups agents that need attention or finish together into
  one alert, drops transitions it already sent and ignores completions older than two minutes. A
  grouped alert names no single thread, so it is never quiet for the thread already on screen;
  tapping it opens h4rn. Tapping a single alert opens its thread; only that exact thread already on
  screen stays quiet. Turning Device notifications off retries the removal until Connect confirms
  the row is gone, and the Android service drops data messages while the switch is off. Signing out
  turns that service flag off at once even when Connect is unreachable, so the old account's titles
  never reach the lock screen, and a removal that could not run is retried when the phone signs in
  again. Revoking a
  phone deletes its registration, so a lost device stops receiving thread titles at once, and
  Settings reports this phone's own registration rather than the account's device count. Operators
  configure one Firebase service account on Connect and supply `google-services.json` only when
  building the Android app, so the app and CI still build without it and Settings says when alerts
  are unavailable.
- **iPhone alerts: the same agent alerts Android has, with the same privacy and behaviour rules.**
  An iPhone registers with Connect through Settings → Notifications → Phone alerts, and an alert
  arrives when an agent finishes, fails, needs approval, asks a question or stops at a limit.
  Tapping it opens that thread; a grouped alert opens h4rn. A foreground alert stays quiet only
  when that exact thread is on screen, and a grouped alert is never quiet. Connect records each
  phone's platform and sends the Android data message or the iOS alert block from the same fixed
  record; an iPhone payload carries only the documented fields, with nothing for a prompt, reply,
  tool output, path or credential. Turning the switch off removes the registration and the phone
  clears any alert still in Notification Centre; signing out turns the local flag off at once. A
  tap that cold-starts the app still opens its thread, and every launch asks APNs for a fresh
  token, so a phone restored from a backup does not keep registering a dead one. The
  iOS build needs no Firebase project: Connect sends to APNs with the operator's own `.p8` key, so
  the app and CI compile without any credential. See
  [docs/mobile-notifications.md](docs/mobile-notifications.md) and
  [ADR-052](docs/decisions.md).
- **A new thread can run in its own git worktree.** Choose **Run in a new
  worktree** in the New thread dialog, with an optional branch name. The daemon
  checks out the project's current `HEAD` on a generated `h4rn/<name>` branch
  (or keeps the branch you name), makes that checkout the thread's workspace,
  initialises submodules, and leaves the main checkout untouched. Settings →
  Worktrees has a per-machine **Location** (an absolute or `~/` path) and
  **Branch prefix** for new checkout names; an existing branch that is checked
  out elsewhere, a non-git folder and a missing git are refused with the
  reason. The thread header and sidebar row show the branch, Settings lists the
  checkout as the thread's own, and clearing still refuses uncommitted work or
  an active session. Thread deletion leaves the checkout alone. New requests:
  `GetWorktreeSettings` and `SetWorktreeSettings`. A destination is claimed
  atomically before git runs, so two threads started at once can never delete
  each other's checkout or branch: a create that finds the folder taken refuses
  (or moves to the next suffix), and cleanup after a failure removes only the
  folder, registration and branch that attempt created. A location that would
  put new checkouts inside the workspace's checkout or its main checkout — even
  the project's parent folder, and from a linked worktree or a bare
  repository's worktree — is refused both when the setting is saved and when a
  checkout is made. A tag that shares a branch's name never hides the branch,
  and an ACP agent configured with a fixed directory refuses a worktree request
  instead of silently ignoring the new checkout. A settings file that fails
  validation falls back to defaults, so a bad preference never stops the daemon
  from starting. See [docs/worktrees.md](docs/worktrees.md).
- **Switch a thread to another harness between turns.** The harness name in the thread header, and
  **Switch harness…** in the command palette from any view, move the thread to another installed
  harness (or configured ACP agent, and model) without losing its history or workspace. The switch
  is one durable decision: the stored thread and the divider are written together, and only then is
  the old session ended. Its resume id is cleared, and the first turn on the new harness continues
  from a bounded handoff of the journaled conversation — whether it began as a Send, a message
  promoted from the queue or an auto-resume — using the same byte budget and never shortening your
  request. Settings the new harness does not offer, including a mode or effort a configured ACP
  agent never advertised, are dropped to its safe default and reported; the transcript shows a
  quiet "Switched from Claude Code to Codex" divider, and every turn keeps the harness that really
  ran it. A switch is refused with a plain reason while a turn is running, a message is queued or
  parked, a rate-limit resume is armed, or an approval is waiting; the refusal carries its own
  advice. See [docs/provider-switch.md](docs/provider-switch.md) and
  [ADR-048](docs/decisions.md).
- **Agents can link pull requests from inside a thread, and outside agents can work with h4rn
  over MCP.** Every harness session now gets h4rn's own tools through its existing per-session
  token: `link_pull_request`, `unlink_pull_request`, `list_thread_pull_requests`,
  `watch_pull_request`, `unwatch_pull_request`, `thread_status` and
  `list_forge_pull_requests`. They act on the calling thread and accept no thread id, so a token
  cannot reach another thread; Settings → Sharing & access turns them off per harness. Agents
  h4rn did not start — Claude Code or Codex in your terminal, and other local MCP clients — can
  connect to `/mcp` with OAuth (authorization code + PKCE, dynamic client registration). Outside
  agents are in **Labs** and off by default: Settings → Labs → **Outside agents (OAuth)** turns
  them on. While it is off, the OAuth and discovery routes answer 404, an outside-agent token is
  refused on `/mcp`, no sign-in can be created, and Settings → Sharing & access hides the
  outside-agent section behind one plain line saying the feature is in Labs. Turning the switch
  off revokes every grant and drops every waiting sign-in in one durable write, so turning it
  back on does not revive them. Only you can grant one: the client's browser shows who is asking
  and where it would return, and the request is
  approved in h4rn → Settings → Sharing & access, where you pick **Read only**, **Supervised**
  (threads run at approval-required) or **Full access** with no preselected default. Tokens are
  scoped, expiring, revocable and stored only as digests; a revocation is durable and a replayed
  code or refresh token kills the grants it produced. A supervised message carries its ceiling, so
  raising the thread's mode later cannot lift it. The OAuth and MCP routes exist only on the
  loopback listener and refuse another site's page. The same page shows the MCP URL with a Copy
  button and lists connected agents with Revoke. Redirects are admitted only to `https` or
  localhost, and the OAuth endpoints are rate-limited in aggregate and per validated client.
  A turn already delivered may still finish after its grant is revoked or the switch is turned off,
  and a Full-access grant has no ceiling; the other limits are listed in
  [docs/outside-agents.md](docs/outside-agents.md#known-limitations). See
  [docs/outside-agents.md](docs/outside-agents.md) and [ADR-046](docs/decisions.md).
- **Share one thread with a teammate through an expiring guest link.** A link is
  bound to one thread and one browser, lasts 24 hours, and works through the
  Connect relay when the machine is linked; without Connect it works only in a
  browser on this machine. The guest sees that thread's real events — messages,
  replies, plans and tool output — and can attach up to four files (10 MB and
  32 KB of text per message; at most 8 messages and 20 MB waiting); they never
  see diffs, other threads, files, terminals or settings, and they cannot answer
  the agent or change the model. Every message they write waits as a **Request**
  above your composer and in the sidebar; **Send** runs it as a normal turn with
  the thread's current permissions, **Dismiss** deletes it and its files.
  Settling the thread, Stop sharing, a new link, turning Settings → Labs → Guest
  links off, or the 24-hour expiry ends the link and deletes waiting files; an
  expired link is swept at startup and periodically. The journal stores only
  hashes of the link token and the browser cookie, only an admin device may copy
  the URL, and the page through Connect never runs on Connect's origin with
  daemon HTML.
- **Issues from every forge and Linear sit beside your projects, and can be linked to a
  thread.** The new Issues page reads each visible project's tracker, grouped per account, with
  open/closed, assigned/opened/mentioning filters, a per-project visibility toggle and search that
  runs on the tracker. Selecting an issue opens it beside the list with its body, state, labels,
  assignees, comments and linked pull requests. Where the account allows it you can comment, edit
  the title and body, replace labels and assignees, and close or reopen (with a reason where the
  tracker records one); a repository no local project owns is read-only, and only the project's
  designated remote is writable, so a fork never writes to its parent; ownership is read from the
  checkouts on every write, so removing a project or repointing `origin` takes effect at once
  rather than after a cache window. Choosing a filter or search that is already applied leaves the
  list alone, and two accounts on the same host let the person choose which one reads each project
  in the Projects menu. GitHub, GitLab, Gitea/Forgejo and Azure Boards are supported; Azure reads
  the work-item types the project actually defines, keyed by type, so a process without `Issue` or
  without `Bug` still lists, and each type closes on its own finished state. Bitbucket Cloud
  removed its issue API in August 2026, so each such project shows a note and no request is sent.
  What each tracker can do comes from its capability row (Linear's arrives in
  the response's own optional field, so an older client's forge list keeps its
  shape), so the page hides a filter, the labels
  editor or the close-reason picker where it would fail, and a request that names a comment page
  carries the provider's continuation (Gitea returns a discussion whole and
  reads the whole label catalogue, even when a server caps its pages smaller
  than the 50 rows asked for). A GitHub duplicate close resolves the
  picked number to that issue's own
  id, and Linear's `duplicate` workflow state shows as closed. A Linear API key connected under Settings → Source control is
  stored like a forge token, never returned and never echoed in an error; pick a team per project
  and its issues appear beside the forge ones, with comments. Issues link to threads through the
  journal, survive a restart, are always read live, and appear with pull requests in the thread's
  linked items. New requests: `ForgeListIssues`, `ForgeGetIssue`, `ForgeListIssueComments`,
  `ForgeCommentIssue`, `ForgeUpdateIssue`, the `Linear*` connection/team/issue requests, and
  `LinkIssue`/`UnlinkIssue`/`ListThreadIssues`. See [docs/forges.md](docs/forges.md).
- **Claude Code and Codex conversations can be imported and continued.** Add
  project → Import finds the conversations those harnesses already saved on this
  machine, grouped by git checkout with GitHub remotes named `owner/name` and
  other folders under "Other folders". Git repositories with three or more
  conversations active in the last 30 days are checked by default; Review all
  shows everything with Select all and Select none. Importing registers new
  projects and creates one thread per conversation with its title, harness,
  model, working folder and kept messages (the first request plus the newest
  user and assistant messages, 200 in total, each with its timestamp; tool
  activity, attachments and setup context are left out — for Codex a turn's
  canonical user event wins, so the generated environment block and the
  project's private AGENTS.md instructions never reach the import, while a turn
  with no canonical event keeps its context). A canonical prompt is stored
  exactly as written — its indentation and trailing newline included — and only
  the comparison key is trimmed. A rewound Codex rollout streams the byte prefix
  it inherits from the rollout it replaced, so its original request and reply
  stay in the imported conversation. The transcript is kept as it was
  written — a long first prompt is stored whole and the handoff applies its own
  ceiling later — and a record is streamed past attachments and tool output
  instead of being dropped for its size; discovery uses the same streaming
  reader, so a short prompt beside a 5 MiB attachment is still offered. A single
  record over 48 MiB — text, a
  tool result or an attachment — skips the conversation with a warning, and
  retention stops as soon as a limit is crossed, so one oversized conversation
  cannot grow memory toward its file size. Each source session id is
  recorded, so running the import again only adds what is new; a transcript
  without one is identified by its path, size and content. The claim and the
  new thread are written in one transaction, so overlapping runs and a crash
  cannot import a conversation twice, and the claim uses the identity the full
  parse found, so two copies whose session id sits past the scan's head still
  import once. Progress is visible and counts the
  conversations finished, with the limits a scan hit, and the import keeps
  running if you leave the view; reopening it shows the current counts.
  Discovery is read-only, skips
  `~/Downloads` (including through a symlink), offers at most 100
  not-yet-imported conversations and 4 GiB per project per attempt (once a
  project's quota is full its other Claude Code transcripts are not read at all,
  while one already imported is still recognised; Codex rollouts are still
  peeked to learn their project), and skips
  transcripts over 4 GiB, conversations over 32 MiB of kept text or 100,000
  records; the list shows what a scan could not read. Imported threads land in
  Done with their own message times and stay there after a restart — including
  their finished agent and their place in the sidebar, which sorts by the newest
  imported message rather than the moment h4rn wrote the thread; their replies
  render as finished history — never as a live or paused stream — and the thread
  says **Imported from** with the conversation's own time instead of a duration
  and token count it never had. An imported thread starts a session when you send
  its first message: it prefers the harness's own resume — spent once that session
  starts — and falls back to a bounded handoff of the saved history (16,000 bytes
  by default, `H4RN_HANDOFF_BYTES` clamped to 1,024–64,000) before your exact,
  unshortened request, including when the harness exits after starting a resume it
  cannot honour, and a Stop during that retry ends the turn interrupted. The
  request is sent once: the fallback never includes the current turn's own prompt
  in the history block, so a large request cannot push the recent messages out of
  the handoff. The handoff reads the history from the thread's journaled messages,
  so no second copy of the transcript is stored. A long prompt still crosses a
  paired connection: a replay arrives in bounded pages, and an oversized frame
  is split into chunks the client joins, so no message is shortened to fit.
  Message text is never logged and
  token shapes are redacted before storage. See [docs/import.md](docs/import.md).
- **Fork a thread at any finished turn and carry on separately.** Each finished
  turn has a **Fork from here** action, and the thread menu and command palette
  can fork from the latest turn while it is settled. The fork is an ordinary
  thread with the same project, workspace, harness, model, permissions and
  reasoning settings, titled `<original> (fork)`, and its transcript is
  everything the source showed through the one turn you chose — messages with
  their attachments, tool calls, delegated rows, plans, error and limit rows,
  and a reply that was still streaming — each with its own time and in the
  order the source showed it, by the journal's own sequence, so a prompt sits
  above its reply and a prompt queued behind a running turn stays above that
  turn's reply. Each copied turn starts at its own first record's time. A
  copied turn keeps its completion's token usage, change set and real status: a
  turn the daemon lost to a restart copies as interrupted, not as a success,
  and a delegated row shows its child's final state. An imported turn has no
  completion of its own, so it copies as completed rather than as an
  interruption. A turn is only offered
  when the journal has evidence it ended: copied history, or a turn that
  really started and settled (or was interrupted by a restart). An older
  journal that stored a host loss without the turn's completion is read the
  same way: the stored loss ends the turn it interrupted, so a later settled
  turn stays forkable, and a restart writes that turn's missing completion so a
  thread that was running when an older daemon stopped leaves Working. A prompt that
  never started is not a turn, so it is left out of a later turn's copy and
  cannot itself be forked. The copy owns its attachment blobs and adopts them
  all or nothing: if any file is gone, the fork fails and the retains made so
  far are rolled back, along with their per-thread files, instead of a
  transcript pointing at the source's files; a failed journal write rolls back
  the same way.
  A prompt that has an answerless finished turn can be forked too. The provider
  keeps its own conversation where it can copy the chosen turn: Codex's
  `thread/fork` copies through that provider turn, so an earlier turn is still
  exact after the source carries on, and Claude Code's `--resume <id>
  --fork-session` is used only while the chosen turn is still the source
  session's tip, re-checked when the fork starts. While Claude Code reads that
  saved conversation, the source's next send is acknowledged at once (it has a
  turn and a durable row) but its dispatch waits, and that wait never holds the
  thread's session-switch lock, so a later send is still answered at once. The
  fork's first message is written before its copy is waited on, within one
  deadline that starts when the source's copy gate opens: Claude Code reports its
  session only after the first user frame, so a fork that waited for that report
  first would never copy at all. A
  provider still reading the source at the deadline has its process shut down and
  fenced, and the source is released there — after the copy is stopped, before
  the handoff session starts — so a message sent afterwards can never reach the
  fork. A fork whose copy is confirmed only by its first answer keeps using that
  session without being sent its own history again; the handoff is owed to the
  next session, whether a restart or that session dying. A Stop that lands
  before the fork's prompt is written — including while its claim waits — shuts
  the copy down and releases the source at once. A thread that has not started a session of its own
  never lends a borrowed session id to another fork. Any other case — a harness
  without native forks, a source that moved on, or a native fork that dies
  before it starts — sends a bounded handoff of the copied history instead,
  stopping before the current turn so a message queued during the startup is
  never sent twice. A fork shares no live session, queued message, approval,
  parked prompt or rate-limit schedule with its source; a queued or claimed
  message is not a turn, so it is never copied into the turn it waited behind.
  A source's queued message that is later promoted waits for the copy gate too,
  exactly as a send does, so the fork cannot read it either way. An older
  journal that filed a queued prompt under the running turn keeps the prompt
  with the next turn that starts and has no prompt of its own; one that never
  became a turn is not given to a later turn, and a fork at or after that point
  is refused with a clear message — fork from an earlier turn or start a new
  thread — rather than copied without a row the source showed. Only the new
  thread's summary is published on the live feed, in the same append lock scope
  as the copy, so no later event can arrive first and make a client drop it as
  stale; a fork of hundreds of turns never stalls other threads, and the copied
  transcript arrives through the same paged history as any thread. A fork of a worktree
  thread starts in the same workspace path. The thread header says **Forked
  from** with a link back, and the lineage survives a restart; deleting or
  archiving the source never affects the fork. A turn that is still running or
  waiting in the queue is refused with a message to wait for it. New request:
  `ForkThread`. See [docs/fork.md](docs/fork.md).
- **A prompt can run on a schedule or when a webhook fires.** Settings →
  Scheduled tasks creates a task with a workspace, harness, model, permissions
  and prompt, then runs it once, every N minutes or hours, daily or weekly at a
  local time, or on a five-field cron expression in a chosen time zone. A run
  can start a new thread, continue one thread, or keep one thread with a fresh
  session each time. The daemon owns the timer and stores tasks and the newest
  100 runs in the journal, so they survive a restart; a slot missed while the
  daemon was down runs once, and a slot whose previous run is still working is
  skipped and recorded. **Run now** starts a task by hand, even while it is
  paused, and History links to the threads it created. A webhook task gets a random path with Copy and Rotate;
  the path is a secret, so lists and change events carry only a "has a URL" flag
  and an admin request reveals it. It accepts POST only, checks the path before
  reading the body, caps the body at 64 KiB, allows 30 deliveries a minute and
  answers 202 before the run starts. Prompts can use `{{body.path}}`,
  `{{headers.name}}`, `{{query.name}}`, `{{body}}` and `{{request}}`; each value
  is wrapped as untrusted request data, and the secret path and credential
  headers are redacted from everything a prompt or transcript sees. Admission is
  atomic, so one slot starts one run even across a pause or two simultaneous
  deliveries; run history and the advanced clock commit together; and a failed
  journal write retries only that run while the real next slot is kept, so a
  retry never becomes a second run and a slot waiting for its retry is never
  read as due again. A once slot is taken when it is admitted, so a pause
  during the run cannot arm it again, and a spent Once task stays spent across
  edits and resumes; only a different date, time or time zone names a new slot,
  and a run is refused until that marker is durable, so a crash cannot re-arm
  it; a spent marker written before time zones joined that identity is migrated
  when the daemon opens it. A schedule that cannot name its next slot is
  disarmed and paused in the same write — it records the reason, offers
  **Resume** instead of **Pause**, and releases its thread's checkout — instead
  of starting a thread on every backoff; a failed write retries the pause with
  its failure, and the pause checks the task's current settings under the same
  write on the first attempt and on the retry, so fixing the schedule meanwhile
  keeps the task enabled and lets that slot run once while the original failure
  stays in the history. On open, a task is paused only when its newest
  clock-scheduled run is that disarm failure — a **Run now** pressed after it
  changes nothing; a row whose timestamp cannot be read and
  that never failed to run is left as stored, keeping its checkout protected.
  Daily and weekly times
  run only at the first occurrence in a fall-back hour, cron returns the
  earliest UTC instant among that hour's jobs, and the editor's default zone
  comes from the daemon. The editor also says why when it cannot reveal a
  webhook URL.
  Webhooks follow the configured `--bind` and any extra bind, never the tailnet
  or LAN listeners.
  A thread with an enabled task keeps its worktree through a clear. See
  [docs/scheduled-tasks.md](docs/scheduled-tasks.md).
- **Threads can change permission mode, model and reasoning effort mid-thread.**
  The model chip in the composer now opens a thread-controls panel: permission
  mode, model, reasoning effort and (on Codex) fast mode. A change applies to the
  next turn — in place where the harness can switch (Claude Code's `set_model`
  and `set_permission_mode`, Codex's per-turn model, effort and sandbox, ACP
  `session/set_model`/`session/set_mode`/`set_config_option`, OpenCode's session
  model and permissions), otherwise by closing an idle session so the next turn
  resumes the conversation on the new settings. The thread summary reports the
  live values and a thread that differs from this device's defaults shows them
  quietly beside its model. Plan mode is offered for Claude Code and for ACP
  agents that advertise it; reasoning effort for Claude Code and Codex; fast mode
  for Codex. A value the harness cannot honour is refused with a clear reason.
  New requests: `SetThreadRuntimeMode`, `SetThreadModel`,
  `SetThreadReasoningEffort` and `SetThreadFast`; `CreateThread` accepts
  `reasoning_effort` and `fast`, and older daemons/threads without the new fields
  still deserialize. `⌘⇧A`/`Ctrl+Shift+A` opens the permission picker
  (Acknowledge moves to `⌘⌥A`/`Ctrl+Alt+A`), and Settings → Threads → New
  threads sets the default permission mode on this device.
- **Threads can commit, push and open a pull request.** The thread menu's **Commit, push and
  PR…** panel shows the workspace's real branch, upstream, ahead/behind counts and its staged,
  unstaged and untracked paths, and whether a rebase, merge or cherry-pick is in progress. Commit
  records the index, or stages tracked and new files first when **Include unstaged changes** is on;
  it refuses a detached `HEAD`, an in-progress operation or an empty index, runs hooks (never
  `--no-verify`) and reports a hook's output. Push creates an upstream on `origin` when asked and
  is never forced: a non-fast-forward rejection or a bad credential is reported as exactly that.
  **Create pull request…** offers title, body, base branch (the default branch is preselected) and
  a draft flag; the daemon checks the remote without running any hook (or submodule recursion) and
  then pushes first when the branch needs it and opens the request. When the real push does run,
  its hooks run as usual and a hook failure stops the open, exactly as a push from the panel.
  **Generate** can fill the commit message or the pull request text from a model chosen under
  Settings → Source control (Off by default, coding agent, or text generator, plus custom
  instructions); it fills the field only and never commits, pushes or opens anything. Only the
  staged diff (capped, binary files named), recent subjects, or the branch's commits and diff stat
  are sent, wrapped as untrusted input. See [docs/git-actions.md](docs/git-actions.md).
- **Threads remember the pull requests that belong to them, and can watch one for you.** Link a
  PR by pasting its URL or picking it from the repository's open PRs in the command palette
  (`Link pull request…`), or let opening a PR from h4rn link it automatically. Links are stored in
  the thread journal, so they survive a restart, and the thread header shows a quiet badge with the
  PR number, its state and `+N` for more; the badge opens a linked-items panel with open, watch and
  unlink. The PR page lists the threads that link to it. A linked PR can be watched: while the
  thread is active the daemon polls every two minutes, sharing one poll across threads watching the
  same PR, and wakes the agent with a plain-language message when a check fails, the required checks
  pass, the remaining checks finish after a failure, someone else comments or reviews, the branch
  starts to conflict, or the PR merges or closes. GitHub is polled conditionally, so an unchanged PR
  costs no full read. Each event is reported once per watch; a watch ends after ten comment-only
  wakes in a row, eight failed reads in a row, or when the thread is settled, and a rate limit only
  pauses it. The state beside every link is read from the forge, and a failed read is shown as
  unavailable rather than guessed. After a reconnect the badge reads the linked PRs once for the
  wakes the client missed, so a PR that merged offline is not left showing as open; a PR that
  changed without a wake updates when the panel opens.
- **Thread titles are written by a model.** A new thread still appears immediately with the first
  line of your first prompt, then a title of at most 60 characters replaces it through the normal
  thread update. Settings → Threads → Title model picks Off, Claude Code (run once in an empty
  folder with no tools) or a text generator you configure under Settings → Providers → Text
  generators: an OpenAI-compatible chat API (OpenAI, OpenRouter, Ollama, LM Studio) or Anthropic.
  Codex is not offered as a title agent: its flags remove nothing model-visible, so a Codex thread
  keeps its first-line title, or uses a text generator. Generators have a Test button that sends a
  tiny prompt and shows the provider's own error; keys are stored on the host like forge tokens and
  are never returned to a client. Plain `http` base URLs are accepted only on loopback; everything
  else must be `https`. Only the first prompt text and the workspace folder name are sent. A
  failed, timed-out or empty answer keeps the first-line title and logs once. Renaming a thread
  yourself saves the name in the thread menu, and no generated title ever replaces it. Subagent
  threads keep the title their task gave them. With no agent picked, the default mode uses Claude
  Code for a Claude Code thread and keeps the first line for every other harness, so a prompt is
  never handed to another provider unasked. See [docs/text-generation.md](docs/text-generation.md).
- **Title generation keeps keys and prompts where they belong.** No redirect is followed, so a
  `3xx` from a generator cannot forward the key or the prompt to another host. Claude Code runs
  with no tools, no MCP servers and no user configuration in an empty folder under the system temp
  directory — never in the data directory beside `keys/` — and one 30-second deadline covers
  version discovery, the run and cleanup. It gets exactly `--tools ""`, `--strict-mcp-config`,
  `--setting-sources ""`, `--disable-slash-commands`, `--permission-mode dontAsk` and the title
  instruction as its system prompt, so it has no shell, no MCP servers, no hooks and no plugins.
  When it fails, the daemon quotes the last line of stderr (the error) instead of the banner before
  it. Any spelling of `</untrusted_request` in the prompt or folder name is escaped, so untrusted
  text cannot close the delimited block early, and the untrusted prompt is never repeated or
  mistaken for instructions.
  A stored key is scrubbed from provider text, Test results, logs and errors before truncation, and
  a reply that echoes the key is discarded. A generator's endpoint, kind and key are read as one
  snapshot so a title job can never pair an old key with a new URL, and a new configuration is
  published only after it is on disk. Key presence is cached, so listing generators never calls the
  keychain, and keychain reads and writes needed by a save or a job run off the async worker. Both
  files are written atomically under one lock, so concurrent saves lose nothing. The Coding-agent
  picker defaults to **Follow the thread's agent** (no agent picked); choosing Claude Code hands
  every thread's title to it. Turning titles Off starts no job and logs nothing per thread. Removing
  the selected generator turns titles Off rather than borrowing a coding agent, a generated title
  that beats the create reply is kept, the rename dialog keeps your draft, the add-generator form
  forgets the key and its fields on Cancel and after saving, a Test spinner always clears (including
  on an unexpected response) and a Test no longer blocks other requests on the same connection, and
  OpenAI-compatible requests send no `max_tokens` (OpenAI's own API gets
  `max_completion_tokens`).
- **Review a branch or one commit, and send line comments to the agent.** The IDE diff pane's
  source picker now offers Uncommitted (HEAD), the turn, Branch and Commits. Branch review compares
  the working tree with the merge base of a base branch, so commits made on the base after the fork
  stay out of the review; the base is the upstream's default branch, then `main`, then `master`,
  and can be changed from the repository's branches. A remote `HEAD` that no longer resolves is
  skipped rather than becoming a dead base. The file list carries git status, added and removed
  line counts, renames and untracked files, and stops at 2,000 entries with a visible truncation
  note; the daemon stops reading `git ls-files` at the first entry inside the workspace past that
  cap and ends git, so a tree full of build output is not walked to the end (a workspace below the
  repository root skips paths outside it, so it may read further down the listing). Untracked line
  counts stop at a byte budget and say `no counts`, and an unreadable or binary new file is marked
  instead of reading as an empty addition. Commits lists the newest 100 commits in the branch range
  and shows one commit's files against its first parent (a root commit against the empty tree),
  following a rename to the parent's old path and reading only the committed blobs, so a large
  working copy does not hide a small commit. A shallow clone's boundary commit says its parent is
  missing instead of pretending every file was added. Commit ids are validated before git sees
  them; a tag or branch name is refused, while an annotated tag's object id is peeled to its
  commit. Both wider lists re-read when entered and on Refresh, and the base-branch list loads for
  the repository rather than the open file, so a slow one still fills the picker after the file
  list and the diff have appeared. The daemon resolves the default base to a branch name and the
  pane keeps it, so the default and that branch picked by name are one comparison. With no base,
  the pane says why and **Compare with HEAD** switches to Uncommitted. Every file still shows the
  existing binary and too-large states, with the file list and comment actions left usable.
- **The diff pane follows the editor tab and stays on the file you pick.** Entering the diff shows
  the active tab's file, and switching tabs follows the new one, but a file chosen inside the pane
  — the phone Turn picker or a Branch or Commits row — stays until you choose another, switch
  editor tabs, or switch the diff source. A reply that arrives after a newer pick is dropped, so a
  slow Branch file list or an older diff answer never replaces what you chose; the base-branch
  picker's own list belongs to the repository, so it still arrives after the diff. The picker shows
  the new source while it loads. The path bar always names the file on screen, including a diff
  whose tab was closed since the diff outlives its tab. Replies for a previous workspace are
  dropped too, so switching threads never shows one project's diff in another. A Branch or Commits
  review that was still loading when you left comes back with one file-list read, reopening the
  tab the review was started for.
- **Line review comments go to the thread's composer as plain context.** Select a line or range in
  any diff mode (click, Shift-click, or the keyboard) and write a comment. Each comment remembers
  the exact diff it was written on — the turn's id, the commit's sha, the resolved base's name —
  and the label printed above the diff is display text only. The daemon prints a short one (a
  turn's trailing id characters, a commit's short sha, the base's name) for people to read; it may
  repeat or change without moving a comment, because the full request is what matches. A branch
  comparison is keyed on the base the daemon resolved, so the default base and that branch picked
  by name keep the same comment inline. Pending comments sit under their lines while that scope is
  open and are listed with their source when it is not, survive switching files and modes for the
  thread (in page memory; a reload clears them), and can be edited or deleted. **Send to agent**
  appends one quoted block per comment (path, side, line range, the quoted lines, the comment and
  the diff source) to the composer draft; nothing is sent until the person presses Send. There is
  no mock data behind any of it: every list and diff comes from git in the thread's workspace.
- **The daemon can run as a per-user service.** `h4rnd service install` writes the
  shipped systemd user unit (or launch agent, or Windows scheduled task) with the
  running binary's absolute path and current data directory, then enables and
  starts it. `status` reports installed/active/enabled, `restart` and `logs` work
  on every platform, and `uninstall` stops and removes the service without touching
  the data directory. Installation is idempotent, refuses a binary under
  `target/debug` or a temp directory unless `--force`, and mentions
  `loginctl enable-linger` on Linux when lingering is off. Reinstalling an
  unchanged launch agent that is already running leaves it alone; on Linux a
  changed unit that is active is enabled and restarted after `daemon-reload`,
  so its new `ExecStart=` and environment take effect immediately and it still
  comes back at login, while an unchanged or stopped unit goes through
  `enable --now`. On Windows the
  task is named per account (`h4rn-<user>`) and uses an inline launcher that
  waits up to 30 seconds for the updater's installation lock and repairs a
  missing `h4rnd.exe` itself before starting the daemon, so it starts after an
  interrupted update even when the binary there is an older image without
  `--recover-only`. A task that an older release registered under
  the machine-wide `h4rn` name is removed by the next install or uninstall. The
  systemd unit keeps a `$` in the executable path literal (systemd does not
  expand variables there) while still escaping `$$` in arguments.
- **`h4rnd update` installs signed daemon releases.** It finds the latest GitHub
  release for the repository baked in at build time, downloads the archive for
  this target triple and `SHA256SUMS`, verifies the hash and a minisign signature
  over `SHA256SUMS` against the compiled `H4RN_UPDATER_PUBKEY`, and replaces the
  binary atomically. The previous binary is kept for `h4rnd update --rollback`; a
  running service is restarted, and an active turn stops the update unless
  `--force`. Builds without a public key refuse to self-update and print manual
  steps instead. Release builds with the signing key now publish
  `SHA256SUMS.sig`; an archive signature alone is not accepted.
- **The updater secrets are a pair.** `H4RN_UPDATER_PUBKEY` gives a build the key
  it verifies with, and `TAURI_SIGNING_PRIVATE_KEY` produces `SHA256SUMS.sig`. A
  release with the public key but no private key now fails in the release
  workflow instead of publishing archives every daemon refuses to install.
- **Updates are one-at-a-time and interruption-safe.** An advisory lock beside the
  binary serializes updates, rollbacks and startup recovery, and staging files are
  created exclusively with unique names. On Unix the replace and the rollback are
  each a single `rename` over the install path; on Windows the moved-aside binary
  is restored by the next start (or by the scheduled task's recovery step).
- **The backup rename is its only commit point.** The rollback copy no longer
  goes straight to `h4rnd.previous`: it is copied into a unique temp file beside
  it and its checksum sidecar is staged. The old sidecar is removed before the
  backup is renamed, and the new one is published afterwards as an optional
  extra check. A crash or failure before the rename leaves the old backup in
  place, with its sidecar when that is still present; one after it leaves a
  backup that `--rollback` still accepts after its size and executable checks.
  The new backup can therefore never sit next to the old backup's checksum, so
  the last good release stays rollbackable. `--rollback` and startup recovery
  refuse a backup that is missing, empty, not executable
  on Unix or, when a record is present, does not match it; recovery leaves the
  files in place and says what to do. On Windows `h4rnd update` rewrites the
  registered task's launcher before it renames anything. If that task exists but
  its action cannot be read (missing PowerShell, a failed or non-zero query, or
  unparsable output), the update now refuses before any rename unless `--force`,
  and prints the manual recovery steps. A legacy task that passed no
  `--data-dir` is migrated with the daemon's default data directory, which is
  what it was already using. The launcher waits for the installation lock and
  repairs a missing binary itself, so an interrupted update or rollback comes
  back up even from a task registered by an older release. The update releases
  the lock before it dispatches the restart, so the launcher never waits for the
  update that started it.
- **A legacy Windows migration cannot leave the daemon stopped.** Migrating the
  machine-wide `h4rn` task stops it, so the idle guard probes the service once
  more immediately before the migration. If that migration ran and the binary
  replace then fails, the update starts the service again, or explains that the
  task was stopped and that `h4rnd service restart` brings it back. A refusal
  before the migration, or a task that belongs to another installation, leaves
  the running daemon alone.
- **A turn that starts during the final step is not cut off.** The idle check is
  repeated after the new binary is in place and immediately before the restart.
  If a turn started, the binary stays installed, the restart is skipped, and the
  update says to run `h4rnd service restart` when the turn finishes. Release
  metadata requests keep a short total timeout; asset downloads use a 30 s
  idle timeout and no total limit, so a large archive on a slow link can finish.
  On Windows a failed `/End` when the task is not running is harmless and only
  the start step must succeed.
- **`h4rnd update` probes the daemon it will actually restart.** The guard
  resolves the registered unit, plist or task first and uses that service's own
  endpoint, in the daemon's order: a `--bind` in the registered command line,
  then `H4RN_BIND` from its environment (systemd `Environment=`,
  `EnvironmentFile=` and the user manager; launchd `EnvironmentVariables`; or
  the account-wide Windows environment), then the compiled default. The
  updater's own `--bind` is never used, so an idle second daemon on the CLI's
  port cannot make a busy service look safe. A source that cannot be read (the
  systemd user manager environment, an `EnvironmentFile` the manager names, or
  the account-wide Windows environment)
  leaves the service unverified, and the update and `--rollback` refuse unless
  `--force` is passed. The guard is checked again
  right before the binary is replaced and again just before the restart, and it
  fails closed: a daemon that is active or listening but does not answer
  `/healthz` blocks the update, as does a health response without `active_turns`.
  The update only restarts the service when that unit/plist/task runs the binary
  being replaced; a failed restart is a warning, not a failed update. The Linux
  command line comes from `systemctl --user show -p ExecStart --value` and the
  environment from `systemctl --user show -p Environment -p EnvironmentFiles
  --value`, so a runtime drop-in that sets `H4RN_BIND` is seen. The unit files
  (with reset-and-override drop-ins and `%h`) are read only when systemctl
  cannot answer.
- **Windows service reporting has two limits.** `h4rnd service status` reports
  `enabled: unknown` there, because Task Scheduler's states do not map cleanly to
  "starts at logon", and `h4rnd service logs` prints guidance instead of following
  a file because the task runs without a console and the daemon writes no log
  file. Task names are per account, and a task installed by an older release
  (which started `h4rnd.exe` directly) keeps working and is migrated the next
  time `h4rnd service install` runs. macOS service status reports
  `enabled: unknown` unless `launchctl print-disabled` could be read, instead of
  assuming the agent is enabled.
- **Preview HTML files in the right panel.** A report, chart or mockup the agent wrote can be
  opened from the Files tab's new action on `.html`/`.htm` rows, or from a relative HTML link in
  an agent message. The Preview tab reads the file through the daemon, inlines its relative CSS,
  JS, images and fonts from inside the workspace, and renders it in a `sandbox="allow-scripts"`
  iframe with a `default-src 'none'` CSP, so page scripts run without gaining access to h4rn, its
  cookies or its storage. The desktop and mobile shells serve the prepared page from their own
  `h4rn-preview` origin (a `srcdoc` frame would inherit the window's `script-src 'self'`); the
  browser build keeps `srcdoc`. The prepared document starts with a trusted doctype and the policy,
  so no malformed comment in the workspace file can put its markup ahead of the CSP. Limits are a
  400 KiB text read for the page and its stylesheets and scripts (one secure-transport frame,
  escaping included, so a smaller file that needs more than the frame once serialized is refused
  as too large instead of closing the session), 360 KiB per binary asset and 10 MB for all embedded
  copies. That frame bound applies to the secure transport, which closes a session on an oversized
  frame; the plain loopback connection has no frame bound, so large listings and the editor's 2 MiB
  reads are delivered whole there. The budget is charged for each copy as it is inserted, including
  a file reached again through an imported stylesheet, and an insertion that would not fit is left
  out and reported, so the page is never built past the cap; fetching stops once the budget is
  spent. References cover styles, scripts, images, every `srcset` candidate (workspace candidates
  inlined or removed, `data:` and `https:` ones kept), `<video>/<audio>/<track>`, `<source>`,
  `<iframe>`, `<object>`, `<embed>`, SVG `href`/`xlink:href` and CSS `@import` of a workspace
  stylesheet, which is inlined as CSS text. Links in the page ask in an inline bar before opening
  in the system browser, and that bar freezes its URL until the user answers. It reloads when the
  file or an asset changes on disk (the workspace watch is shared with the IDE and re-sent after a
  reconnect), expands to full
  width in the main area, and opens in the phone panel sheet. Files outside the workspace, over a
  size limit, or not UTF-8 show a plain message instead, and the selected file is still watched so
  recreating it reloads the preview. On an Android WebView without document-start script support,
  where Wry's fallback would add script hashes to the CSP and silently block every page script, the
  preview turns itself off with a plain message asking for an updated System WebView instead of
  showing a page without its scripts. MCP Apps, a headless browser and dev-server proxying are not
  part of this change.
- **Bitbucket Cloud and Azure DevOps pull requests.** The forge layer now understands two more
  providers. Bitbucket Cloud takes an Atlassian API token (account email plus token, HTTP Basic) or
  a workspace, project or repository access token (Bearer); app passwords were retired in July 2026
  and are no longer offered. Access tokens cannot read `/user` or `/user/workspaces`, so the add
  form sends the workspace's detected Bitbucket repository and the daemon validates the token
  against it. The client lists open pull requests, applies the documented `q=` author, reviewer and
  source-branch filters so pagination stays server-side and pages never repeat, reads the raw PR
  diff from `/pullrequests/{id}/diff`, rebuilds comment threads from `parent` chains, and maps build
  statuses onto checks. Azure DevOps Services takes a personal access token (Basic with an empty
  username), lists active pull requests, reads commits and iteration changes, builds a unified diff
  page by page from the iteration's `commonRefCommit` and `sourceRefCommit`, maps thread statuses
  (`fixed`, `closed`, `wontFix`, `byDesign`) to resolved, and combines PR statuses with blocking
  policy evaluations as checks. Remote detection understands `bitbucket.org`, `ssh.bitbucket.org`,
  `dev.azure.com`, `ssh.dev.azure.com`, the legacy `vs-ssh.visualstudio.com` SSH host and legacy
  `*.visualstudio.com` URLs. Bitbucket Server/Data Center and Azure DevOps Server are explicitly
  unsupported. Neither provider can re-run checks from this surface, and the UI shows that reason
  the same way it does for Gitea.

- **Notifications, Open at login and the tray are real settings.** Settings → Notifications now
  controls OS notifications on the desktop app (the Tauri notification plugin) and in the browser
  (the Web Notification API, asked for only when a switch is turned on; there is no separate
  Allow button). Approvals and waiting questions, finished and failed turns, and a linked machine
  going offline notify only when the window is not focused or a different thread is open.
  Replay follows the journal-head boundary named by the subscribe answer. On a first connect
  nothing was replayed, so every frame held during the handshake is live even when its sequence
  sits at or below the head the answer names; a resumed subscribe treats events at or below its
  boundary as history. A subscribe that outlives its own 6 s request
  keeps holding the buffer until its answer closes the replay at that boundary (or the socket
  drops it for the next subscribe to replay); an older daemon that accepts a live-edge subscribe
  without naming a boundary delivers those frames untagged, because nothing was replayed. A Done
  follows the daemon's thread summary and needs a live completion for the current turn: a thread
  moved to Done by another client, or a replayed completion followed by a live tick, says nothing.
  A failure is
  the turn's own outcome, not the tab's reputation, so it alerts even after a manual move to Done;
  a failure whose thread no summary has named yet waits for that summary, and a subagent child's
  failure is dropped once the summary names its parent. A live completion is spent
  on the one daemon transition it caused: a manual tab move by the person discards it once the
  daemon accepts the move, and a reconnect clears every remembered completion. The notifier keeps
  the last streamed summary per thread separately from list snapshots: a routine refresh only adds
  threads the stream has not named, so a list that answers Done before the completion and its
  upsert cannot swallow the finish. A
  turn that hands off to a queued turn says nothing, an interrupted turn that lands in Done reads
  “Stopped: the turn was interrupted.”, and a token or turn limit reads as “Stopped”, never
  “Finished”. A burst in one thread
  waits for a quiet period (1 s of no new event, capped at 3 s) and announces the latest message.
  Clicking a notification focuses h4rn and opens the thread. Subagent child threads stay quiet (the
  parent's mirrored approval covers them and their own failures are dropped); an approval or
  failure that arrives before the summary names the child is withdrawn when that summary arrives,
  and an answered approval cancels that
  thread's queued notification unless a newer approval replaced it. The choices persist per device
  (`h4rn.notifications`): approvals and finished turns on, host offline off. In the browser a
  denied OS permission is shown as “Blocked in system settings”, and a still-undecided permission
  renders the switches off without forgetting the stored choice; the desktop notification plugin
  cannot detect a blocked permission, so Settings says nothing about it there rather than claiming
  a state it does not know. Host offline covers only the machines this device is linked to through
  the relay; the machine the live transport reaches is always online. That machine comes from the
  peer, not the account's device rows: a relay link names the machine pairing recorded from
  `machine_devices`, and a direct connection uses the connect machine the daemon reports in `hello`
  from its own signed-in session. Only when neither exists does `hello`'s local host name stand in,
  narrowed to the one host it names; a shared name can no longer say which machine the transport
  reached and matches neither. A verified machine keeps all of its hosts online, including WSL
  siblings. A
  due alert fetches linked presence once more before delivery and is
  dropped if the host came back, the fetch failed or the client disconnected. A direct-only session
  hides the row and says why. On Linux the desktop notification plugin passes `replaces_id = 0`, so
  a later message for the same key stacks instead of replacing; coalescing still limits it to one
  message per quiet period.
- **Open at login** registers the desktop app as a login item through the autostart plugin.
- **Keep running in tray** adds an Open h4rn / Quit tray icon and makes the window's close button
  hide h4rn instead of quitting while agents keep working; the shell stores the choice so the
  close handler knows it before the UI loads. Launching h4rn a second time shows and focuses the
  hidden window, and a macOS dock click does the same, so a tray icon the Linux desktop never shows
  cannot trap the app. Hide-on-close is only enabled when the tray icon was actually created: if
  the shell cannot add one, closing quits as before and Settings disables the switch with an
  explanation. Both startup rows are hidden in the browser and on mobile.
- The mobile build does not send notifications yet, and Settings says so instead of offering
  switches that do nothing.
- **The composer picks files with `@` and runs commands with `/`.** Typing `@` at a word boundary,
  or pressing the `@` button, opens a caret-anchored list of the thread's workspace files; typing
  filters it with a path-aware fuzzy match (`src/comp` finds `apps/ui/src/components/…`). The index
  walks the daemon's existing directory listings, skips dependency and build folders, and reuses
  one cached walk per host and workspace. `↑`/`↓` move, `↵` or `Tab` inserts, `Esc` closes and
  leaves the typed text, and a click inserts too. The `@query` token becomes the workspace-relative
  path plus a space, quoted when the path contains spaces (`@"src/with space.ts"`). Typing `/` as
  the first character opens the actions h4rn already has for the thread — stop the turn, changes,
  subagents, the terminal, the IDE and a new thread — and choosing one runs it and clears the
  slash text. While a menu is open its arrows and accept keys do not fire prompt history or send;
  IME composition never opens or drives it. On a phone the same list is a sheet above the keyboard.
  Harness-native slash commands and skills are not listed: no harness publishes commands through
  h4rn and h4rn defines no skill invocation of its own.
- **Steer a running turn, and edit or reorder the queue.** Settings → Chat chooses whether a reply
  sent while the agent works waits in the queue or goes into the running turn; Cmd/Ctrl+Enter (or
  adding Shift when Enter inserts a new line) uses the other action, and the send button shows which
  one it will take. Steer is offered only for Codex, whose app-server has a real `turn/steer`: the
  request names the turn the person saw, so a turn that ended in the meantime is refused instead of
  catching a newer one. Claude Code's stream-json stdin is a queue of turns rather than a mid-turn
  channel — a frame written while a turn runs is sometimes folded into it and sometimes becomes a
  second turn, and its result stream cannot say which — so Claude is not offered Steer and the
  daemon refuses it with a clear error instead of guessing; its follow-ups use the queue. A steer is
  delivered at most once: the daemon records the delivery before the agent sees it, puts a message
  back only when the agent definitely refused it, and reports a timeout without sending it twice.
  Queued messages are durable across a restart, appear at the end of the thread as dashed rows, and
  can be sent now, edited in the composer, removed or moved up and down without a promotion racing
  the edit; an edit in the composer keeps the person's own draft separate, and a failed journal write
  leaves the queue exactly as it was. Starting work by hand — a send, a Send now, an idle promotion
  or a steer — cancels an armed auto-resume, so the message behind it is promoted instead of waiting
  for a schedule that no longer fires. `Cmd/Ctrl+Shift+Enter` steers the oldest queued message (while
  a turn is really running) and `Alt/Option+Up` at the start of the composer edits the newest; both
  appear in Settings → Shortcuts. The queue's contents are not part of the thread summary, because a
  full queue can be larger than a paired connection's frame: the summary counts the messages and the
  client pages the rows in.

- **Unsent composer text survives a reload, an app restart or Android killing the webview.** Every
  draft is stored under its own key for a host and thread, so one tab never erases another
  thread's draft; for the same thread the most recent edit wins, including when both tabs type
  inside one debounce window — the later edit is saved and the tab whose queued edit lost updates
  to the text that won. Writes happen after a short debounce and are flushed when the page hides.
  A sent message clears only the
  text that was sent: a newer draft written in another tab while the message was in flight stays,
  and a failed send keeps the text so it can be retried. Sending a prompt recalled with `↑` does
  not clear the unsent draft recall preserved; it comes back when the send finishes. A draft for a
  thread the daemon is still starting stays in memory under its temporary id and moves to the real
  thread id once it exists, and is never written under the temporary id. Every write carries its own revision (a
  timestamp plus a per-tab id), so two tabs writing in the same moment cannot be confused, and a
  send clears only the revision the composer was showing rather than whatever storage holds when
  the reply finishes; a removal that failed is retried only while storage still holds that
  revision. Drafts nobody has touched in 30 days are dropped when the app loads, and the store
  keeps at most 200, dropping the oldest; a draft whose age cannot be read is never treated as the
  oldest, and a corrupt value is dropped from storage. Attachment bytes are never persisted: a
  restored draft is its text, and files must be attached again. A draft changed in another tab
  appears in the open composer only when that composer has no unsaved edit of its own.
- **The new-thread box follows the host and folder you see.** Its prompt is saved per host and
  folder, and the last folder used on a host is remembered for the next time the dialog opens. The
  box stays disabled with a quiet “Connecting…” until a host is known, so no text is typed before
  there is a slot to keep it in. The folder's draft switches only when you commit the folder (leave
  the field, press Enter, or pick a project), not on every keystroke; an empty folder means the
  default one it will use. Switching folders, or the daemon's own host changing before you pick
  one, shows that slot's text and moves nothing. Start sends exactly the text on screen to the
  folder on screen, even when you typed the folder but did not commit it, and clears only the slot
  that text came from — only while it still holds what was sent.
- **The composer recalls earlier prompts.** With the caret on the first line and nothing selected,
  `↑` walks back through the prompts already sent in this thread and `↓` walks forward, finally
  restoring the text that was in progress. Recalling a prompt does not touch the stored draft, so a
  reload still brings back what you were typing; editing the recalled text replaces it. Multi-line
  prompts keep stepping with the caret at their first line. The history is read from the thread's
  own user messages, so it needs no separate copy and works on any device that can see the thread.
  Typing leaves history mode, and an open menu or IME composition leaves the arrow keys alone.
- **Harnesses: run any ACP agent as a local command.** Settings → Harnesses can now store any
  number of local ACP agents (display name, unique instance id, executable, literal arguments,
  environment overrides and a thread-workspace or fixed working directory). A new `acp` harness
  kind reuses the shared ACP session runtime, so prompts, tool calls, plans, permission requests,
  cancel and `session/load` resume behave exactly as they do for Antigravity; the Antigravity
  fallback transport and limit parsing stay in its own adapter. The new-thread picker lists
  configured agents and reads the models each one advertises. Writes need the `admin` scope and are
  persisted in `acp-agents.json`. Installed state comes from resolving the executable, and a version
  is shown only when the agent reports one during `initialize`; h4rn does not install or update it.
  See [docs/acp.md](docs/acp.md).

### Changed

- **CI runs the Android app's unit tests.** The Android job used to only build
  the APKs, so the Kotlin tests never ran, including the one that fails when a
  language misses an alert string. It now runs them after the build with
  `scripts/mobile-android.sh test`, and a failing test fails the job and
  names the language and string. Editing a translation reruns them locally.
- **The `thread.acknowledge` shortcut moved off `Mod+Shift+A`.** It is now
  `Mod+Alt+A` (`⌘⌥A` / `Ctrl+Alt+A`); `Mod+Shift+A` opens the new permission
  picker. Shortcuts help and the command palette show the new binding.

### Fixed

- **The IDE's status bar names the workspace's real branch.** It showed the
  word "main" for every workspace; it now shows the thread's branch, and
  nothing when the workspace has none. The search panel's result count and
  "result cap reached" note stay on one line in every language, ending in an
  ellipsis with the whole text on hover if the panel is too narrow.
- **Revert files too notices a line-ending change, takes its checkpoint in a fraction of a second, and works next to an uninitialised submodule.** The plan compares two trees built the same raw way instead of reading the worktree through `.git/info/attributes` or a global attributes file, a 3,000-file checkpoint dropped from about 62 s to under half a second, an empty submodule folder no longer blocks every restore, the executable bit follows git's owner-bit rule, recovery refuses a root that became a symlink, a live subagent session gets no prompt while a restore commits, and the dialog's reason reads the removed turns instead of the message's own row. A file that is there but cannot be read, or a folder git cannot open (its files would go unlisted), makes the checkpoint incomplete (the restore refuses and names it) instead of looking absent and being deleted; an error found in the worktree as it is now says so rather than blaming the checkpoint, and a path ending in a carriage return gets its own bytes back rather than those of the same name without it. It still needs the Labs switch.
- **A burst of finishing agents after a turn start stays one phone alert.**
  When a turn start sent the collecting alert group early, that group's timer
  could still fire and send the next group before its own window closed, so
  agents finishing together arrived as separate "C finished" and "D finished"
  alerts instead of "2 agents finished". Each group now waits out its own
  window.
- **Outside-agent revocation is cheap to refuse and leaves other work alone.** A made-up token no
  longer waits on an admitted call before it is answered, so it cannot serialize every outside RPC,
  and `DELETE /mcp` is counted against the same aggregate limit as the OAuth routes. Revoking one
  grant only drops the tool token of a session with a turn running under that grant: a session whose
  next turn belongs to another live grant or to the person keeps its tools, and one that did lose
  them starts a fresh session with a fresh token on its next turn instead of running without h4rn's
  tools. The Settings revoke and the Labs switch are covered by the same protocol-level ordering
  test as the client-facing revokes.
- **Thread controls keep what the model really offers.** The Fast row now
  follows the thread's current model instead of its harness (Codex advertises
  service tiers per model), and the model catalogue a session reports is saved
  with the thread, so a daemon restart no longer falls back to the static list
  or silently starts a Codex thread on another model. Each model's Fast answer
  is saved beside that catalogue too, so a switch made while no session is live
  still hides Fast for a model without a tier and refuses it rather than
  guessing from the harness; a model whose tier nothing has described shows no
  Fast row, in the composer and in the New thread dialog. OpenCode's in-place
  mode and model switches have request-shape tests.
- **Outside-agent access can no longer outlive or slip past a revocation.** A tool call binds the
  turn that admitted it (so a slow delegation or PR watch cannot inherit a later, wider turn), and
  every revoke — Settings, `POST /oauth/revoke` and `DELETE /mcp` — waits for admitted calls and
  in-flight prompt writes before it returns and drops the affected sessions' tool tokens. A PR watch
  and its grant survive a restart, and its journal writes are ordered so a stale snapshot cannot
  bring a removed watch back. A resumed ACP session with no mode catalogue is refused unless full
  access was asked for, and the refused turn now starts a fresh session instead of failing every
  later send on the same resume. A replayed refresh token stays recognisable for the family's whole
  life. The outside surface no longer offers `stop_thread`, and a Full-access grant stops after 24
  hours.
- **A harness switch keeps the whole reply around its handoff.** Text the adapter
  reports while the switch is recording that the new harness took the prompt is
  merged like live output, so a long reply is no longer cut off at the hold's bound;
  a stream that ends inside that window applies its reply before the turn is
  settled; and a journal that refuses the acceptance or the handoff clear is
  retried with a backoff instead of being reported as durable (a Stop still ends the turn), so a request never stays marked
  undelivered beside the turn it ran.

- **A guest link's answers and repeated messages survive a crash.** A guest
  request's resolution could be marked as sent before its event was durable, so
  a crash in between lost the owner's answer; the marker is now written only
  after the journal holds it, and startup compares every finished request with
  the journal and raises an answer that is missing. A second delivery of a guest
  prompt that may already have reached the agent now gets its own transcript id,
  so both messages show instead of the second disappearing behind the first.
  Recovering a card whose row update failed gives the thread its pending request
  back (so the link is not treated as idle and auto-settled) and announces the
  card again under a new sequence, which is what a live owner needs to hear it;
  the guest's page still shows one card. Every thread's append, its guest row
  write and its broadcast remain one ordered step, so a client never loses an
  event because another thread's event slipped in between. Startup raises a
  finished request's answer before an expired link's rows are cleaned up, and an
  answer is found by its request id rather than by reading the thread's whole
  event log.
- **Rewind files restores the right bytes or refuses.** The selected message's
  own checkpoint now decides the restore, so a later turn never overrides it;
  the checkpoint covers untracked files as well as tracked ones, and keeps
  renames (a staged rename included), symlinks and executable bits; it also
  records which ignored paths were present, so a turn that empties `.gitignore`
  or forces an ignored file into the index never makes a restore delete that
  file, and nothing under an ignored folder is touched even when the turn
  removes the rule — those paths are named instead; an ignored file a tool
  captured before the turn wrote it comes back while one only captured mid-turn
  refuses and names the path; a path the checkpoint proves absent is removed
  even when a mid-turn capture holds it; git paths resolve from the repository
  root and anything outside the thread's worktree is refused; a failed `git`
  read aborts instead of deleting; a restored file is written with the exact
  bytes it had, so a CRLF or filtered file comes back unchanged whatever
  `.gitattributes`, `.git/info/attributes` or the global attributes file says,
  and its own permission bits are kept (a 0600 `.env` stays private) with only
  the executable bit toggled; a failed symlink unlink or write rolls back
  instead of writing through the link; a rollback keeps its journal until it is
  on disk and restores the exact mode; backups, restored files and folders are
  flushed, new folders one level at a time; startup recovery checks the
  journal's path is still the thread's worktree and that its root is the
  workspace's repository root, and both it and a live rollback refuse a parent
  that is now a symlink or leads outside that root, keeping the journal;
  startup recovery surfaces an unreadable journal on its thread and keeps
  booting instead of stopping the daemon; and the answer says files were
  restored only when the restore really changed one.
- **Rewind and fork stay honest about messages still being delivered.** An edit
  now waits for a steer's write to return instead of cutting the turn it was
  about to join, a queued steer is marked in flight before its `sending` write
  so a rewind in that window cannot surface the same text twice, and a promoted
  prompt whose grant was revoked before delivery goes back to the queue instead
  of vanishing. A fork made after an edit copies only the live conversation, so
  removed text never returns, and a fork at a removed turn is refused with a
  clear message.
- **A fork whose journal write fails never appears.** The fork's handle became
  reachable before its summary was durable, so the periodic refresh could
  publish a thread whose copy then failed to record — a row a client could open
  and send to that never existed. The fork now starts with the summary's own
  signature, so only the fork's successful write publishes it.
- **A fork confirmed by its first output neither re-copies nor re-sends its
  history.** A provider that reports no session leaves the fork with no id of
  its own, but the borrowed source id stayed, so the next start after a restart
  forked the source again and silently dropped the turn the fork had already
  answered. The attempt is now spent durably at that confirmation, while the
  session that answered keeps using its copy without the journaled history
  again; the handoff is owed to the next session, after a restart or that
  session dying.
- **A Stop during a fork's native copy releases the source at once.** If the
  stop landed after the native start returned but before the fork's prompt was
  written — including while the prompt's claim was still waiting — nothing
  confirmed or fenced the copy, so it kept the source's copy gate until every
  later source Send waited out the 70-second backstop. The unused copy is now
  shut down and the source released immediately.
- **A native fork whose provider answers with a failed result falls back to the
  handoff.** A real Claude Code fork of a missing session prints an `is_error`
  result after the prompt and exits 1; that used to count as the copy finishing,
  so the turn failed and later sends retried the same dead native fork. A failed
  completion or an error before the copy reports a session is now the copy
  dying: the same turn runs on the handoff and later sends keep the fork's own
  session.
- **A fork keeps its copied steers marked as steers.** The copy wrote the
  steered rows without their journal marks, so a fork of that fork read them as
  an older daemon's queued prompt and dropped them, and one more turn made the
  fork refuse to fork at all. The marks are now written for the fork in the same
  append as its copied transcript.
- **A queued or steered message is never silently duplicated, vanished or
  reordered.** A promoted prompt whose write may already have reached the
  adapter is no longer retried on a replacement session after a detach, and a
  rate-limit pause no longer parks such a prompt for the schedule to send
  again: it becomes the visible **May have been delivered** row the person
  decides on. Every path that promotes the queue's oldest row — the normal
  next turn, a new send that arrives while the thread is idle, and **Send
  now** — treats that write the same way, so a daemon that restarts with a
  message still queued cannot write it twice. An ordinary send to an idle
  thread now keeps the same durable delivery claim as a queued one, and a
  refusal does not also put it back in the queue: its text is already the
  turn's prompt in the transcript. A claim written by an older daemon, which
  did not record where the message came from, is restored as a queued message
  instead of being dropped. An accepted steer keeps its text when the
  transcript append fails (the append is retried, then the text returns as a
  visible row, and a successful retry leaves no claim behind), a direct steer
  re-checks its outside grant under the session lock, an unclear steer's row
  appears at once instead of only after a restart, a refused promoted message
  goes back to its original place in the queue, a Stop the person saw
  acknowledged on a possibly-delivered prompt still ends the turn interrupted,
  and an accepted prompt clears only the rewind handoff it actually carried.
  The composer's draft for an unconfirmed send clears as soon as the matching
  **May have been delivered** row appears, instead of inviting a second copy,
  and a draft that differs from the row only in surrounding whitespace counts
  as the same send. A journal written by a build that parked a queue
  promotion whose write had already started recovers that text as the visible
  row too, and the pause's firing applies the policy's continue prompt instead
  of sending the parked text again.
- **A refused prompt survives a crash right after its turn is recorded.** A
  prompt the daemon refused because its outside grant was revoked could sit in
  neither the journal's claim nor the queue between the turn's settlement and
  the write that put it back, so a daemon that stopped in that window lost the
  person's text. The settlement now carries the refused claim back as a normal
  known-unsent queue row in its own write, and holds it out of the promotion
  it just made, so a restart shows the message and never sends it on its own.
- **Switching harness drops the old provider's rewind point.** A pending
  native rewind names a message in the conversation the thread is leaving, so
  the new harness cannot apply it; its first turn used to fail and need a
  resend. A switch now turns that boundary into the bounded handoff the kept
  history already needs and journals the same "fell back" notice the adapter
  refusal path publishes.
- **A steer that is still being written is never also shown as uncertain.**
  When its turn settled while the adapter write was in flight, an edit in that
  window turned the steer's claim into a "may have been delivered" queue row,
  and the same text then appeared delivered and queued, so Send again delivered
  it twice. Claims whose write is in flight are now left alone until it
  returns, and a successful steer clears any queue row that racing edit could
  have made.
- **An idle paired device can resume its session after its path drops.** The
  resume grace was counted from the last application frame, so a device that
  had been quiet for longer than four path timeouts (8 s by default) — and had
  only been sending health probes — was evicted before its resume token was
  checked, and refused as unpaired. The grace now counts from the last
  authenticated record, probes included, so reconnecting from a dead LAN path
  to the relay still resumes the same session.
- **A native fork starts by sending its own prompt.** Claude Code prints nothing
  for a natively forked session until the first user frame arrives, so waiting
  for its session report before writing the prompt made every Claude fork wait
  out the whole copy deadline and fall back to the handoff. The fork's prompt is
  written first, within the single copy deadline that starts when the source's
  copy gate opens. A provider that never
  reports its session still confirms the copy with its first output, and one
  that stays silent is shut down and fenced; the source is released after the
  copy is stopped and before the handoff session starts.
- **A steered message stays in the turn it was written into.** A replay read
  every extra user row in a running turn as an old daemon's queued prompt, so a
  fork of a steered turn dropped the steer and the next turn was refused as
  ambiguous. Steered rows now say what they are, so a fork keeps the steer in
  order and every later turn stays forkable; a prompt an older journal really
  filed under a running turn is still recovered the same way.
- **A thread that was running when an older daemon stopped leaves Working.**
  The journal's host-loss recovery already ends that turn for forks, but the
  restart's repair looked only for a turn with no status at all, so its
  completion and the finished phase were never written. The restart now finds
  the turn in the wire rows too and finishes it.
- **A linked worktree inside a metadata folder no longer counts as the main
  checkout.** A workspace sitting inside the folder git calls the main worktree
  no longer proves that folder is the main checkout on its own: the workspace
  must be the main worktree itself, or the folder must hold a file the
  repository tracks. A location inside the real main checkout is now refused
  even when the thread started in a linked worktree under a metadata folder's
  parent, while a linked worktree nested in its own main checkout
  (`repo/.worktrees/one`) still works.
- **A metadata parent no longer passes for the main checkout on a tracked name
  from inside its own worktree.** With the metadata directory at `meta/.git` and
  a linked worktree at `meta/docs`, the tracked `docs/README.md` resolved to the
  worktree's own file and made `meta` look like the main checkout. A tracked
  name now counts only when it is the folder's own file, not one inside the
  workspace or another registered worktree, so that location is refused when
  saved and when a checkout is made.
- **A worktree create interrupted before it registered its checkout no longer
  stays behind.** When the destination's claim proves the create and there is no
  admin dir, the next start removes an empty destination folder, deletes the
  branch h4rn made under the usual guards, and retires the record instead of
  retrying it forever.
- **A repository whose `HEAD` tree has no files cannot prove its main checkout
  from a linked worktree, and this is now documented.** h4rn refuses locations
  for that project rather than guess, until the repository tracks a file or
  names its main checkout with `core.worktree`. See
  [docs/worktrees.md](docs/worktrees.md).
- **An idle connected device no longer loses its encrypted path.** The daemon
  closes a path that has carried no packet for two seconds, but it counted only
  data and acknowledgements. A session with nothing to say sends no data while
  its client keeps probing every 250 ms, so it was dropped as silent and had to
  reconnect. Any authenticated packet, a health probe included, now keeps the
  path open.
- **A worktree location is refused wherever it would put a checkout in a working
  tree.** Saving the location and creating a thread now find the real main
  checkout even when the repository keeps its git directory elsewhere — a
  `--separate-git-dir` repository, a submodule — instead of naming `api.git` or
  an admin directory, and also refuse a location inside any sibling linked
  worktree, not only the main one. When the main checkout cannot be proved, h4rn
  refuses the location instead of taking the first worktree registration, which
  may be a linked worktree, so it never creates a checkout inside the real main
  checkout by guessing. A folder git reports as the main worktree only because
  its git directory is named `.git` counts only when it really holds the
  checkout, and as a last check no folder on the destination's way up may belong
  to the same repository. The same reading of the repository decides both the
  project folder's name and the destination that is checked and created, so a
  location that passes is exactly the one used. The check uses one complete
  worktree snapshot, so an admin entry git cannot read refuses the location
  rather than allowing a nested checkout. A bare repository's refusal says the
  destination is its git directory and to choose a folder outside it.
- **A registered project whose folder is gone no longer blocks every settings
  save.** Its location check is skipped when the folder or its git repository
  no longer exists, so one deleted project or unmounted volume cannot stop you
  saving a worktree location. A repository that is still there but whose main
  checkout cannot be proved still refuses.
- **A failed worktree create no longer leaves its checkout behind when the
  daemon stops.** Create admission closes at shutdown, running creates finish by
  adopting their checkout or rolling back, and the daemon waits for those
  rollbacks. A thread that committed in that window keeps its checkout. The
  create writes an atomic intent before touching git and marks the registration
  before checking out, so a kill in the checkout hook is recovered next start.
  The ownership token is also written into the folder's claim before git runs,
  so a kill between the registration and the mark is recovered too. A checkout
  folder deleted while its registration and mark remain is finished from the
  registration's admin dir, and the removal is marked before git runs, so a kill
  between the removal and the progress write still deletes the branch h4rn
  made. Recovery removes only a checkout it can prove this create made (a
  registration that names its path and branch, plus the owner marker or, before
  the marker was written, the matching claim token), retries a locked worktree after it is unlocked, and never
  runs a repository-wide prune: a moved worktree h4rn did not make keeps its
  registration. Once the checkout is removed, that step is recorded, and the
  next start finishes from the record itself: it deletes the branch h4rn made
  only when the branch is not registered, not checked out and still at the
  commit the create began from, then retires the record. A branch deletion git
  refuses is retried on a later start instead of being lost, a start reports
  only checkouts it actually removed, and a thread working in a parent folder is
  not mistaken for one using the checkout. A thread's checkout is never
  touched.
- **One daemon owns one data folder.** Startup takes an operating-system lock
  before restoring threads or sweeping recovery and holds it until shutdown, so
  a second daemon on the same folder exits without adopting or clearing the
  first one's checkouts.
- **A base or commit change keeps the tab its review was started for.** When a
  Branch or Commits list is still loading, changing the base or the commit now
  reopens the tab that list was started for instead of the file from before it,
  and leaving and returning mid-read still reads that list once. Pressing
  **Refresh** while a list is still out does the same, so the review never
  jumps back to the file it was on before the load began.
- **A harness switch hands the conversation over once.** The first turn on the
  new harness carries the journaled history exactly once, including after a dead
  native resume retries the same prompt; a message still waiting in the queue is
  never folded into that history, and a request that repeats queued text is told
  apart by its recorded id rather than by matching words. An imported conversation
  with no native resume gets its history even when the new session reports its id
  before the first prompt is delivered. Answering an approval while a turn is
  being stopped no longer deadlocks the daemon, an approval dropped with its
  replaced session is resolved on every client, the Changes panel no longer counts
  the switch divider as a turn, and a switch to a configured ACP agent lists that
  agent's own models. See [docs/provider-switch.md](docs/provider-switch.md).
- **A switch stays the one that happened last.** Every approval cue now has its
  own daemon-minted client id, so two agents that both ask approval `7` can
  never answer each other's question; a late handoff-flag write names the switch
  it belongs to and changes only that flag, so it cannot restore an older
  harness, model or resume id. Messages no provider accepted are remembered
  durably, so a restart never reads a queued follow-up back as history. A parked
  prompt stores your request rather than the wrapped handoff, and a failed
  history read keeps the handoff owed for the retry. An imported row from before
  the flag existed is backfilled on restart, the receipt names the import source
  even after a later switch, an ACP agent with no safe mode refuses the switch
  and names what it offers, the old provider's limit countdown leaves with the
  switch, and the IDE's Turn scope follows the newest real turn past a switch
  divider. See [docs/import.md](docs/import.md) and
  [docs/provider-switch.md](docs/provider-switch.md).
- **A turn is only done once the journal agrees, and a refused Send leaves nothing behind.** A
  prompt the provider accepted is durably recorded before its turn can be shown as finished, and
  the switch's handoff flag is cleared first too, so a switch in that window can no longer hand
  the reply over without the request that produced it. The fallback from a dead native resume
  writes only its own fields and only on the switch it read, so a Stop and a switch during that
  write are not undone; a Send the journal refuses rolls its staged turn back (no orphan dispatch,
  no ghost in the queue, no lost countdown), and a switch the journal refuses keeps the old
  provider's limit countdown instead of dropping it. An ACP agent that names only modes h4rn
  cannot map (for example `review-only`) is refused by name rather than treated as having no
  catalogue. Previous Turn and Next Turn skip a switch divider and a user cue, and an imported
  conversation with no assistant turn still shows where it came from. See
  [docs/provider-switch.md](docs/provider-switch.md).
- **A message promoted from the queue is delivered only once the provider takes it.** When the
  daemon's own next turn comes from the queue and that write fails, the prompt no longer comes back
  in the conversation handed to another harness, and a resend is carried once. A harness that
  reports a finished turn and then exits cannot settle it before the journal records that it took
  the prompt, so a switch in that window carries both the request and the reply. While that record
  is being written the daemon waits for it instead of spinning a core, so a busy journal no longer
  costs a busy core. See [docs/provider-switch.md](docs/provider-switch.md).
- **A replaced transcript is offered as the new conversation it is.** When a
  session's path now holds a transcript with a different explicit session id, the
  scan offers it instead of hiding it behind the old path claim. The stored claim
  still hides the transcript when its head names no session of its own, or names
  the same id.
- **A stored import claim is matched for what it really is.** A session id that
  merely looks like a path key (`path:vendor:42:nightly`) stays a session id, so
  a transcript whose id appears only late in the file is not offered again. The
  claim's kind is now stored in the key itself — `session:` before an id,
  `path:` before a file — so a session id spelled exactly like a canonical path
  key cannot be read as one or collide with a different transcript's path
  claim. A database written before that is upgraded once, inside one write
  transaction when the journal opens: every claim is read first and written back
  with its own thread and path, so two claims can never merge into one, and a
  session whose original id is spelled like a path key is classified from the
  import metadata its thread already stores rather than from that spelling.
  When a full project recognises a transcript by path, the file must still match
  the size and content fingerprint stored with it, and every claim stored for
  that path is checked rather than only the newest: a transcript imported,
  rewritten and imported again, then restored to the version imported first,
  still counts.
- **A replay page's lookahead row does not read the body it rejects.** The one
  statement that returns a page and its `more` flag now measures each row with
  `octet_length` instead of carrying its text, and fetches a body only for the
  rows the page accepted, so a tiny page followed by a 32 MiB event never reads
  that body at all.
- **The queue you see is the daemon's queue, even after a reload.** A reload or reconnect now
  refetches waiting rows for every thread that has them, instead of leaving them invisible until
  something unrelated happens, and a late reply can no longer put a message back that has already
  started: a summary saying nothing waits is remembered at its own revision, so older answers are
  ignored. A queue longer than one page is read page by page and started over if it changes halfway,
  and a reply carrying only its first page no longer replaces the rows a client already has (editing
  one of 150 waiting messages keeps all 150). Send now and Steer from the queue name the turn the
  person saw and wait until the agent has accepted that turn's own prompt: a stale turn is refused,
  and an unaccepted one moves the message to the front instead of racing it. A steer the agent
  already took is reported as delivered even when its transcript row could not be written, so it is
  never sent a second time, and a refused steer's row is written again instead of being kept only in
  memory. Move down is disabled on the last queued row, and Cancel on an edit restores the draft
  another tab saved while the edit was open.
- **Send now never takes the running turn with it, and a message that may have been sent says so.**
  Send now that falls back to the front of the queue leaves the running turn working, so it finishes
  and then starts the reordered message. Only Send now or Steer that names the turn the person
  actually saw can deliver mid-turn; a client that last saw an idle thread queues its message
  instead. A steer marks itself `sending` durably before the agent is called, then `delivered` as
  soon as it is accepted: a crash after the agent took the text keeps the payload as a **May have
  been delivered** row that can be sent again or discarded, never re-sent automatically, while a
  message the agent never saw goes back to the queue. A closed writer is now a definite pre-write
  refusal in every adapter, so that message also returns to the queue. A failed Send now leaves an
  armed auto-resume in place, a settlement storage refuses retries on its own until the waiting
  message is promoted, a Save that is acknowledged after newer typing keeps the editor open with
  that newer text, and the queue row's hint no longer promises a steer the daemon will move to the
  front instead.
- **A queued message or steer reaches the turn it belongs to, once, with the limits it was saved
  with.** A queued message keeps its sender's grant and ceiling when it is steered: a revoked grant
  is refused — checked again under the session lock immediately before the agent write, so a
  revocation between the read and the write cannot slip through — and a message with its own
  permission limit is never steered into a running turn (Send now puts it first in line instead). A
  steer is held in a durable claim with a known state, so a daemon that stops before the agent
  answers, or a refusal whose restore write failed, puts the message back in the queue at startup
  instead of losing it. An unclear outcome stays marked `sending` and comes back after a restart as a
  **May have been delivered** row the person can resend or discard; it is never recorded as delivered
  and never sent again on its own. A queue promotion now writes the starting turn's delivery claim in
  the same append that removes the queue row, so a daemon that stops before the agent accepts the
  promoted prompt restores it (or shows it as unsure) instead of dropping the only copy. A direct
  steer that names no turn — the client last saw the thread idle — waits in the queue instead of
  landing in a turn that started afterwards, and a direct steer that names a turn that has ended is
  refused even when the thread is idle. A **May have been delivered** row no longer blocks the rows
  behind it: automatic promotion skips it and runs the next confirmed-unsent message. A promote or
  Send now that starts a turn takes the same settings gate a live mode switch holds, a failed write
  leaves no phantom running turn, and a settlement whose write fails keeps the waiting message queued
  rather than handing the agent a prompt storage still lists as waiting. A delayed summary with an
  older queue revision no longer clears loaded rows or ends an edit, and a late Save reply only
  closes the edit that submitted it. Long unbroken text in a queued row wraps at phone width. Every
  path into a turn now uses one delivery claim: a promoted prompt re-checks its sender's grant under
  the session lock just before the write, a timeout after the frame was written stays **May have been
  delivered** instead of being retried as unsent, a direct steer keeps a durable copy even though it
  never had a queue row (and the composer keeps the draft until the recovered row appears), and a
  prompt parked by a rate limit keeps its claim so a crash between the release and the write still
  recovers it.
- **A guest link now shows only what it was allowed to show, at every moment.** An agent error
  reaches you with its full diagnostic — including any path on this machine — while the guest
  gets a plain "The agent hit an error." A thread that settles while a guest message is being
  published no longer gets an unanswerable card: the last placement check and the card's append
  happen under the same thread record lock, so a settle either refuses the card or resolves it.
  A poll that read the journal under a link you stopped or replaced mid-read is refused instead
  of delivering events from after your decision, and replacing the link does not make the old
  browser's poll valid again. A Send or Dismiss never loses its answer: a failed journal write
  leaves a durable marker that the sweep, a restart and Stop sharing all retry, and Stop sharing
  keeps a finished row until its files are gone and its answer is on the wire. Over Connect a
  daemon announces on its relay hello that it admits uploads, and Connect sends no body until
  that admission arrives; a current daemon that stays quiet is an error, never mistaken for an
  older build, while a daemon that does not announce it keeps the older bounded wait. Uploads
  hold a separate capped slot from state and attachment reads, and an abandoned upload gives it
  back at the next ping. A restart no longer loses the guest's answer: a Send is answered by the
  thread's own journal, so a message that reached the thread recovers as sent and one that never
  did recovers as dismissed with its files removed, and its row stays while the link lives so the
  same browser's next poll clears its card. A journaled message is still answered as sent when the
  link expired while the daemon was down, never dismissed along with the link. A Send whose append
  failed leaves nothing queued, so an owner retry delivers the prompt to the agent exactly once,
  and the attachment references it staged are released when the message never arrived — the
  per-thread copy included — without touching a file an earlier message already uses. A guest
  message sent while the agent is working waits in the owner's queue like any other, under the
  same item id its request named, and the promotion keeps that id: the guest's answer is read from
  the journal whichever way the message arrives, so a restart while it waits, while it may have
  been delivered, or after it was taken still answers sent. A refused submission keeps a cleanup
  record when its
  files cannot be removed yet, and the periodic sweep retries that removal for a finished request
  while its link still lives. A card whose journal append failed leaves no pending count behind.
  A card is now published only once its row can be answered: the row's move to `pending` is the
  append's second half, so a Send or Dismiss on a card you can see always succeeds. A card whose
  last step failed is never published, a snapshot hides it until the sweep finishes it, and the
  sweep (not just a restart) finishes a half-published row so a request is never stuck unanswerable.
  Each answer is journaled once, so a Dismiss and a sweep that both hold the same finished row
  cannot emit the same resolution twice. A Send whose append failed on an idle thread leaves the
  thread exactly as you last saw it instead of Working with no turn, and keeps the pause and
  auto-resume a limit had armed.
  A completed upload keeps its slot until its answer holds a work slot, so finished bodies cannot
  pile up past the cap; a cancel releases the daemon's upload slot at once even while its link
  check or the relay queue is still busy, and the admitted state is committed before the go-ahead
  is sent. A refusal gives its upload slot back before its answer waits for queue room, and a
  chunk that waited for capacity is checked against its connection once more as it is enqueued.
  A current daemon's relay socket is marked as one that sends a hello, and while that
  hello is unknown Connect never streams a body: the guest gets a retryable answer instead.
  Capability follows the socket, so a reconnect starts unknown and a hello from a replaced socket
  is ignored; two guest requests waiting for the same hello both see it. A guest exchange over
  Connect is pinned to the one socket it started on — capability, admission, the request and every
  chunk — so a reconnect mid-upload fails retryably instead of streaming to a socket that never
  admitted it, and the capability is read once more as the admission deadline passes. A browser
  that disconnects while its chunked answer is arriving, during an exchange's cleanup or during
  the page fetch takes its waiter and partial body with it. A socket a reconnect already replaced
  no longer reports the machine offline when it closes; it closes exactly the sessions it opened
  and tells their partners, and presence updates are written in order per device and checked
  against the connection they belong to, so the replacement's online state is never overwritten.
  The attach control's keyboard focus ring uses the design system's focus
  colour in both themes.
- **An imported conversation is not offered a second time.** When a Claude Code
  transcript names its session id only in a later record, the import claims it
  under that full identity while a scan's head read knows only the file. The scan
  now also checks the identity stored for the transcript, so an already imported
  session disappears from **Add project → Import** instead of being listed and
  then skipped again. A transcript that names no session id is still keyed by its
  path, size and fingerprint, so a Codex rollout that keeps growing is offered
  again as a new conversation.
- **A linked Linear issue keeps its name when the tracker cannot be reached.**
  The link now stores the issue's human identifier (`ENG-123`) and title, so a
  failed refresh shows those instead of the provider's internal UUID, including
  when Linear reports the issue missing. Links made before this change show
  "Linear issue".
- **Two daemons can open the same old journal at once.** Each column the
  startup upgrade adds now has its check and its change inside one SQLite write
  transaction, so a second daemon waits for the first and sees the column
  instead of aborting startup with a duplicate-column error.
- **Guest links name a listener that can reach them, and survive a dropped owner.** A direct link
  now names the first listener that really serves direct guest routes: an IPv6 loopback bind keeps
  `[::1]`, a loopback `--extra-bind` supplies its own port when the primary bind is a LAN address,
  and a daemon with only concrete network binds says why it cannot share instead of handing out a
  dead link (an existing link reports that it has no serving listener). Every address in
  `127.0.0.0/8` counts as loopback for both the listener and the link's URL, so a `127.0.0.2` bind
  shares normally, and an IPv4-mapped bind such as `[::ffff:127.0.0.2]` names the IPv4 address it
  really listens on instead of `[::1]`, where nothing would answer. A connection from `127.0.0.1`
  to a dual-stack `[::]` bind counts as this machine
  for the guest routes and `/ws`. Connect copies the link state the daemon rendered, opens a 410 on
  the revoked notice, and sends the browser's binding cookie with the page so a bound browser
  reloads to its own state while a fresh one sees "unbound". A Send or Dismiss that already claimed
  its row carries on to `sent`/`dismissed` and deletes its files when the owner's connection drops,
  as long as the daemon keeps running, writes its audit line from inside that work, and each
  connection still runs its handlers to
  completion so no accepted mutation is cancelled; the same holds for a dropped guest upload.
- **An outside agent's grant can no longer be widened, replayed or read from the
  store.** A supervised ceiling now holds for the whole turn it was attached to:
  raising the thread's mode partway through that turn no longer switches the live
  session to full access (the person's next, uncapped turn gets the new mode),
  and a turn stopped by a provider limit resumes under the same ceiling, including
  after a daemon restart. `list_threads` and `start_thread` redact the thread
  title as `get_thread` already did, so a credential pasted into a first prompt
  never comes back from a read-only grant. A revocation cannot lose a race with a
  token's last-used write, and revoking an agent frees its registration slot so
  the "revoke one in h4rn" advice works at the cap; a revocation that could not
  be saved now reports an error instead of success. The daemon accepts an
  `Origin` only when it is its own exact `scheme://host:port` (a page on another
  loopback port is refused) and a `Sec-Fetch-Site` only when it is `same-origin`
  or `none`; the check runs before the rate limiter, so a refused page cannot
  spend the aggregate bucket. `/oauth/authorize` is counted in that bucket, and
  waiting sign-ins are capped per client and in total. The token endpoint checks
  RFC 8707 `resource` against the code's binding, and an approval keeps its
  one-time code in memory only, so the store file never holds a live code.
- **A supervised ceiling now travels with the work it belongs to, and the OAuth
  routes follow the real socket.** A supervised `start_thread` caps its first
  prompt, not only the thread's mode, and the resume schedule stores the
  reporting turn's ceiling in the same ledger write that arms it, so an exit
  report that arrives after the capped turn settled and a daemon that stops
  right after arming both resume at the ceiling. A PR watch created in a
  supervised turn keeps the grant and its ceiling: a revoked grant starts
  nothing, and a live one starts at most at the ceiling. A live mode switch and
  the selection of a session for a prompt share one per-thread gate, so an
  incoming supervised message cannot reuse a session the switch has already made
  permissive. A grant approved without an RFC 8707 `resource` is bound to the
  daemon's own `/mcp` audience; exchange, refresh and use check the same
  binding, and a token with no audience is refused. OAuth and `/mcp` are served
  only by a socket whose bound address is loopback, so a `0.0.0.0` or LAN bind
  no longer exposes them, and the guard also refuses a peer that is not this
  machine. A failed revoke keeps the grant so a retry works and reports
  `Internal` rather than `NotFound`, a spent code is kept while its token family
  is live so a late replay still revokes it, a failed replay revocation is
  reported, a malformed or duplicated `Origin`/`Sec-Fetch-Site` is refused
  instead of treated as absent, `set_harness` commits a switch only after its
  write succeeds, and both browser sign-in screens lost their uppercase eyebrow.
- **A grant is now the exact sign-in that asked for the work, and every later
  turn is checked against it.** The daemon carries a `(client, token family,
  ceiling)` triple through everything that can start a turn later: a queued
  message, a prompt parked by a usage limit, the resume schedule, a PR watch, the
  wake that watch causes, and a delegated child. Delivery re-checks that exact
  family and refuses — settling the turn with a plain explanation and starting no
  session — once it is revoked, including across a restart. Any live token in the
  family keeps it alive, so a watch no longer dies when the one-hour access token
  expires while the refresh token is live, and revoking one family stops its work
  even when the same client holds another live sign-in. A wake turn carries the
  triple, so a watch it re-creates keeps the grant instead of clearing it, and a
  delegated child starts at the calling turn's ceiling rather than the thread's
  newer mode. An auto-resume selects its session through the same per-thread gate
  as a live mode switch, so it cannot reuse a session the switch already made
  permissive. A second approval no longer prunes the spent code of a live family,
  so a late replay still revokes it. Thread titles are redacted before the
  80-character cut, the redactor removes a partial owner-token prefix and
  daemon-issued guest links (`/guest/<token>`), and the MCP URL follows the socket
  that really serves it (`[::1]` for an IPv6 loopback bind, the loopback extra
  bind when the primary is a wildcard or LAN address, `127.0.0.1` for a wildcard
  bind, and unavailable when no loopback socket exists); `/mcp` is mounted on a
  non-loopback bind behind the loopback guard so harness tools keep working,
  while OAuth stays loopback-only.
- **A guest exchange never stalls the relay, and a guest request is one decision with its card.**
  Guest work now runs in its own tasks behind a small concurrency cap, so a chunked 10 MB answer, a
  snapshot or a file write can never block the loop that drains the relay socket or starve other
  paired devices. A submission reserves the pending budget before writing any file and becomes
  visible only once its files are written; ending a link, a new link, settling the thread and the
  Labs switch all take the same lock, so a racing submission leaves no request and no directory. A
  sweep and a Send or Dismiss raise `GuestRequestResolved` before deleting a row, and the event names
  its request, so a crash between the claim and the event cannot leave a card nobody can answer and
  a repeated event cannot clear another guest's hand. A settled thread now ends its guest link from
  the lifecycle tick and from the sweep (including after a restart), and refuses a new link, a
  submission, a Send or a Dismiss; its header hides **Share with guest…** like the row menu and
  palette. The guest page reuses one node per streamed reply and one plan list per turn, so a live
  stream, a reload replay and a plan update each render once, and its "Waiting for the connection"
  notice stays up while it retries. Pairing lost the unused `guest` scope. Connect now sends
  `Content-Security-Policy: sandbox; default-src 'none'` on every relayed answer, downloads PDFs and
  opaque files, and forgets a guest waiter on every failure. Reading a guest link's URL from a paired
  device is audited; reading it on the machine itself is not a remote action. The custom-journal
  fallback uses one in-memory SQLite connection, so its tables do not vanish.
- **Guest links bind the first browser through Connect, and each request and its card stay one
  decision.** The relay now carries the daemon's page-load cookie back to Connect, which checks its
  name, path, `HttpOnly`, `Secure` and `SameSite=Strict` before rebuilding it, so a fresh link opens
  bound instead of showing "opened in another browser". A request is written in a `publishing` step
  before its card and finished as `pending`, and startup either raises the same card or discards the
  row and its files, so a crash never leaves a row that uses quota without a card. Publication
  re-checks the link, the Labs switch and the thread's placement, so an expired, revoked or settled
  guest gets a refusal and leaves nothing behind. Cleanup claims each row with a conditional update
  like Send and Dismiss, so a sweep cannot delete an attachment a Send already claimed or release a
  reservation its writer still owns. Turning the Labs switch off saves the setting and ends every
  link in one transaction, so re-enabling it cannot revive a link. A guest's page also sees only its
  own link's queued messages: a new link never replays the previous guest's dismissed text or file
  names. The LAN listener serves no guest route at all, direct links stay loopback-only, and the
  guest page shows real plan text (not "Step 1"), keys plans by turn, and draws its focus ring on
  the visible attach control. `?thumbnail=0` now serves the original image, not a thumbnail.
- **A guest link follows the address the daemon really bound, and a dropped upload still
  finishes.** The direct guest routes are chosen from each listener's actual bound address: a
  loopback bind, or a wildcard bind whose loopback connection reaches the same port. The guest
  handlers repeat the peer check `/ws` makes and answer 404 to any other address, so a plaintext
  network request never reaches a token. The direct link names the primary listener's port instead
  of the Network-access port, and a full pending queue is refused from the request headers before
  an upload is buffered. A submission or a Send now runs to completion on the daemon when the
  guest's browser or the owner's app disconnects, so a half-written request, its files and its
  quota are never stranded until the next restart. The guest page opens on the state the daemon
  served — expired, revoked, disabled or unbound shows its notice with no composer — and its attach
  focus ring appears only for keyboard focus.
- **A queued message runs at most once, even when the agent hits a limit.** A prompt the agent has
  accepted is never sent again automatically, whether or not it reported work: the turn settles as
  limited with its trace, and the person can resend. Only a write that failed before acceptance is
  handed back to the pause. While a promoted turn's write is in flight, its output is held and
  released in order; a flood of tool updates can no longer push its completion out of the hold, and
  an acceptance that lands between two events still releases the earlier output first, so the turn
  can never stay Working forever. The hold also counts stale diagnostics, so an agent that floods
  the stream with garbage during the write cannot grow it without limit while the completion is
  still kept. The ACP reader now bounds every event it queues, not only session updates: a
  notification or stdout-garbage flood drops the excess like text does, a permission backlog has
  its own small bound, and a permission flood can never delay the exit report. A permission request
  the backlog cannot take is answered at once with the cancelled outcome instead of being dropped,
  so the agent never waits on a request no one will answer and a turn never hangs on it. Below
  that pressure the lanes keep their arrival order, so a permission request that arrives before an
  update is not overtaken. A turn stopped while a closed session's write fails ends Interrupted with
  no transport row, and a prompt is saved for a restart only once a schedule really owns it.
- **Issues follow through on the tracker's answers.** An Azure team project whose name has a
  space (`Platform Team`) now reads through percent-encoded paths and links instead of a 404, and
  Gitea/Forgejo finds a label that belongs to the organization as well as one that belongs to the
  repository, without needing an organization-scoped token for a label already on the issue. GitHub's
  "Opened by me" and "Mentioning me" searches stay on open issues, its timeline is read across up
  to ten pages so a pull request cross-referenced on a later page still appears, and a timeline
  link to another origin is never followed with the account's credentials. A Linear team attached
  to two projects stays writable after one project is removed, Settings shows why a Linear account
  or team list failed to load, and a project whose repository has no matching account is named on
  the Issues page (or the failed account load is named instead). On the page itself, a failed
  "Load more" keeps its button, a page that arrives after its project was hidden or its account
  changed is dropped, saving an edit keeps the comment draft, the linked-items panel tells two
  `#12` issues from different repositories apart and names a Linear team by its key, and the filter
  strip wraps on a phone screen with 44 px targets.
- **The diff pane follows the editor tab in every review mode.** Branch and Commits used to keep
  the file picked from their list while a tab switch moved the pane only in Uncommitted and Turn.
  All four sources now show the active tab's file against the source on screen, and the wider
  file lists stay one click away.
- **Commit mode names the base it reuses.** The commit range has always followed the base chosen
  for Branch (or the repository default), but the pane never said so. The diff header now reads
  `since main` — or whichever base — beside the commit, so a review against a non-default base is
  never implicit.
- **A superseded diff never speaks for the newer choice.** Starting a newer diff or list request
  drops the abandoned one's body as well as its spinner, so changing the base, the commit or the
  lists while a file is still loading never shows the previous comparison's lines under the new
  one. A Branch or Commits tab switch keeps the scope and re-reads its file list when that list is
  still out, so the list and the empty commit range survive the switch. A stale branch-list reply
  no longer stops the newer read's spinner. The revisited-workspace spinner reset and the branch
  generation's move with the workspace already shipped on main; tests now cover them, so a reply
  from the workspace you left is still ignored.
- **Commit, push and pull request follow what git and the forge really say.** A
  branch deleted on the forge no longer skips the push a pull request needs just
  because the local remote-tracking ref is stale: the daemon asks the remote with
  a dry run of the exact push the real push will run, so a separate `pushurl` or
  an `insteadOf` rewrite cannot make it check a different repository. Every
  `pushurl` must report the branch up to date before the push is skipped. That
  dry run skips the pre-push hook, so a failing, slow or side-effecting hook
  cannot block or delay opening the request; the real push still runs it. A
  failing lookup is classified and redacted like a push, so a 403 that echoes a
  credential shows "sign in to the git remote" without the credential, whatever
  the URL's shape (IPv4, IPv6, hostname or port, userinfo or query): the URL is
  parsed and its userinfo, query and fragment removed, with a conservative
  fallback when it cannot be parsed. A URL git prints with raw whitespace inside
  its quoted field is replaced whole — no real URL contains whitespace, and
  splitting at it would leave the rest of the token in the message. A rejected
  non-fast-forward is still named as one when git's advice is turned off,
  because the push's porcelain record is read. A path-limited commit message
  describes the working-tree content `--only` will record, including an edit
  that was never staged, and works in a repository with no commits yet. A push
  result names the remote branch it wrote (still sent as `upstream`, so older
  clients read it) and no longer claims the branch's tracking upstream changed
  when `set_upstream` was false. Opening a pull request gives the lookup, the
  push and the forge call one 220-second budget, inside the dialog's 240-second
  wait, and the forge call fails fast with "rate limited; try again in Ns"
  rather than sleeping past it. An ordinary request keeps its own timing: a
  documented rate-limit reset is waited out before the transfer's timeout
  starts, so a wait longer than one transfer no longer fails a viewer or a
  lookup. See [docs/git-actions.md](docs/git-actions.md).
- **A terminal's reply owner still answers after a resync.** With an old client attached, the first
  viewer to answer owns every reply. But another client that held the query's bytes raw could make
  the owner's snapshot-only claim give way, and the old client's copy was dropped too, so the shell
  received no answer at all. A claim now gives way only to a viewer that could actually be written
  under the ownership rule: any viewer when all of them name positions, otherwise only the owner.
  A positioned viewer that the owner rule blocks can no longer swallow the answer either.
- **Closing a terminal never signals a pid that another process may own, and still ends a shell that
  ignores the hangup.** On Unix a pid is freed the moment the shell is reaped, so a close that ran
  between the reap and the exit report could SIGHUP or SIGKILL whatever process reused it. The
  reader thread now waits for the shell with `waitid(WNOWAIT)`, which reports the exit but leaves
  the shell a zombie, and every real reap publishes the exit under a lock the close holds around
  each pid-targeted signal: the opening hangup, the primary kill (a SIGHUP by pid on Unix) and the
  pid fallback. While that lock shows no published exit, the pid is still this shell's live process
  or its unreaped zombie, never a reused pid. A shell that survives the hangup and has no usable
  process group is still ended, and the session's internal `alive` flag is never taken for a reap
  confirmation. The group's TERM and KILL still go out on purpose, to end the shell's jobs, and
  Windows keeps its handle kill, which holds a process handle rather than a bare pid.
- **Thread settings always describe the session that will run the next turn.** The model list a
  Codex session reports survives the session ending, so an idle thread still offers the models its
  CLI really has (and a new Codex thread starts on the first of them, not on a static default the
  installed CLI may have dropped). A thread created on a model the CLI no longer lists keeps the
  live list, and a switch is still checked against it. Two changes to the same setting are
  serialised, so the summary, the journal and the session record always name the value the session
  ended on. A prompt claimed just as its session died is handed back and delivered on a fresh
  session instead of being written into a dead one. A resumed ACP session now reports the model its
  agent restored, and the summary shows that model instead of the `default` alias. The ACP start
  records the model it selects in place, so the thread controls never name the model the session
  left. A model chosen while a session is still starting is not reconciled away by that session's
  older snapshot, and the New thread dialog adopts the host's live model list whenever it arrives —
  reselecting the same host, or a catalogue that arrives after the dialog opened, never falls back
  to a static model the installed CLI may have dropped, and a model typed by hand is never
  overwritten.
- **Thread settings apply to the turn they promise, and never to one already running.** A
  settings change that lands while a session is still starting no longer detaches the session that
  startup is about to write the turn to (which left the thread Working forever), and only a turn
  whose prompt has not reached the harness yet may be moved onto a fresh session; a change made
  during a running turn applies from the turn after it. Two settings changed at the same time each
  keep their own field instead of one request writing back the whole snapshot it read before the
  other landed. Choosing an ACP agent's `default` model on a live session is deferred to the next
  session instead of being refused. A Claude Code process that exits while a control request is
  outstanding now fails that request at once instead of after a 10-second timeout. The composer's
  model list uses the session's own catalogue (Codex's `model/list`, a configured agent's advertised
  models) once a session has run, falling back to the static list only before the first session, and
  Codex offers `minimal` reasoning effort. An ACP agent that advertises no mode catalogue shows
  "Mode is managed by the agent" instead of all four permission modes, and a start refuses a
  non-default mode it cannot map.
- **The PR watch keeps its promises under races and failures.** A re-watch read
  that a poll overtakes is discarded instead of moving the baseline backwards,
  and a poll read that a re-watch overtakes is discarded the same way, so the
  same failed check is not reported twice in either order. Watch reads no
  longer add the PR to the 30-second checks poller that the PR screens use, so
  ending a watch or a link leaves no poll behind. A watch request during a
  rate-limit pause spends no requests and takes its baseline from the first
  poll after the pause. A wake the daemon cannot deliver keeps the watcher's
  previous snapshot so the next poll retries the same events (bounded like
  failed reads), and both a terminal watch and one at the ten-comment cap wait
  for their wake instead of ending unheard. The thread header badge re-reads
  when the daemon's watch state can have changed — when a wake message is
  appended and when its panel opens — so a merged PR stops offering "Stop
  watching", and messages replayed on reconnect do not each cost a forge read.
- **The Tailscale CLI tests no longer fail for a reason the code cannot fix.** The prompt-CLI test
  wrote a fresh executable script and spawned it immediately; when another test thread forked while
  that write handle was open, the child inherited it and the spawn failed with `Text file busy`
  (os error 26), which `run_until` reports as "off" - the exact CI failure. The tests now run
  `/bin/sh`, which is never freshly written, and each test that expects "off" first proves the shell
  really runs, so a spawn failure cannot pass for the command's result. The shell preflight has its
  own budget, measured separately from the command under test, and the hung-CLI test writes a marker
  as its first act and asserts it: a spent deadline that never started the hung command now fails
  instead of passing for a timeout nobody exercised. The sibling harness fixtures no longer leave a
  write handle to chance: a short-lived `/bin/sh` writes the fake CLI and exits, and the finished
  file is renamed into place, so the test process itself never holds a descriptor another thread's
  fork can inherit. A stress run of the same sequence (writers plus `/bin/sh` churn) produced no
  `Text file busy` failures in 20,000 install-and-spawn rounds; the same sequence failed 254 of
  20,000 before the change (264 in a second run).
- **A reply that reached the pipe before the agent exited is kept, and a queued message survives a
  usage limit even when the queue was already promoted.** A real ACP peer ends its turn with an
  ordinary newline-terminated frame and can exit at once, so the process may be reaped before the
  stdout reader has drained the reply already in the pipe. The supervisor now waits, bounded, for
  the reader to reach EOF before it fails anything still pending, so an answered turn settles
  Completed instead of Failed with the exit report. Reply resolution no longer depends on the event
  consumer keeping up either: the reader publishes into its own queue that one forwarder hands to
  the session in order, so a full 16-slot queue can no longer park the reader before it reads the
  reply behind it (a long `session/load` replay still drains its own history before the next turn).
  That queue is bounded at four session queues: when it is full, the newest ordinary update is
  dropped and counted, so a chatty agent cannot grow memory. A permission request, a transport close,
  stdout's close and the exit report take a reserved path instead: they are never counted or dropped,
  and once more than one session queue of updates is waiting they get the next slot, so a flood of
  text cannot hide the event that decides what a request means or that the agent is gone. While the
  consumer keeps up they stay in the reader's order, so a close never arrives before the words read
  ahead of it. A turn's settlement also stays in order behind the updates the reader had already
  taken. The adapter also tags every update with the prompt generation it follows and
  publishes a turn's settlement behind the updates the reader had already taken. The daemon holds a
  promoted turn's text, tools, plan and usage from the moment its prompt goes on the wire until that
  write returns `Ok`: an adapter that has not accepted the prompt yet can still be draining the
  finished turn's output, so those events are neither published nor journaled, and a write that
  fails drops them instead of keeping them under a turn that never ran. The hold is released in the
  adapter's order when the write is accepted, so the turn's own first words are not lost. Text a
  peer writes after it has read the next prompt still cannot be attributed - ACP carries no turn id -
  so the hold covers exactly everything up to the acceptance. When the queued message was already
  promoted onto a transport that then closed, it is handed back to the exit report's pause instead of
  being failed: its write failed, so nothing it collected can be its own, and the parked prompt is
  delivered after the reset. A turn that already did work is never run a second time: a completed
  tool call (which leaves the running-tool map empty) counts as proof the prompt reached the
  provider, so that turn settles as limited with its own tool card and output instead of being
  replayed. A death observed before the promotion is still held back by a bounded wait for the exit
  report; in the ordering where the completion is published first, the requeue is what guarantees
  the outcome. A pause that binds to a promoted turn saves that prompt on the thread row only once
  the ledger has really armed it, and a claim that finds the turn parked refuses to write it, so a limit landing between
  promotion and claim survives a restart and is delivered once after the reset; a ledger that refuses
  the schedule leaves no prompt on the row for a restart to deliver again. If no schedule can be
  armed (no usage meter, or a ledger that refuses it), the requeued turn fails honestly instead of
  staying pending with no delivery owner, and the thread reads as rate-limited, never as
  `Scheduled` with nothing to fire. A requeue also keeps the dead session's exit status and stderr
  row instead of clearing it.
- **A re-watched PR and a reconnected badge keep their promises.** Every watcher
  generation now comes from one service-wide counter that never reuses a value,
  so a poll that started before an unwatch and re-watch cannot hand its older
  body to the watcher that replaced it. A delivered merge, close or
  tenth-comment wake removes only the watcher it was computed for: if the
  thread started watching again while that message was being delivered, the new
  watch stays. After a reconnect the linked-PR badge re-reads once per replayed
  burst, so a PR that merged while the client was offline stops showing "Open"
  without waiting for the panel to open.
- **Git actions only ever move the branch you asked for, and drafts are real on every forge.**
  Push names one refspec (`refs/heads/<branch>` to the same name on the forge remote) instead of
  relying on `push.default` or `remote.<name>.push`, so a `matching` configuration cannot push other
  branches and a `+` refspec in config cannot force an update; "behind or ahead" is measured against
  `origin/<branch>`, not whatever upstream a branch happens to track, and a fork layout pushes to the
  fork. Opening a draft on Gitea or Forgejo now prefixes the title with `WIP:` because those APIs
  have no draft field, and no forge gets a doubled `Draft:` or `WIP:` prefix. The pull request dialog
  waits as long as the push may take and cannot submit twice. A commit that names paths records only
  those paths and leaves other staged work staged. An older app that saves a title model no longer
  turns the Commit & PR mode off. A rebase, merge or cherry-pick is named in the error before the
  detached `HEAD` it causes, and a credential-shaped string in push output is redacted. The panel
  keeps a typed message when generation is off, shows the live branch (a detached `HEAD` disables
  push and the PR dialog with the reason), never guesses `main` as a base, and shows its busy state on
  **Commit & push** for the whole commit-and-push. Settings → Source control describes the message
  model in its footer and says plainly that non-Claude threads need a configured text generator.
- **A PR watch hears every change since it started, exactly once.** The GitHub
  change probe is gone: the watch reads the PR detail conditionally, so a `304`
  is built from the body the account's shared cache returns rather than from the
  watch's own earlier snapshot, and a merge, close or conflict another reader
  already saw is no longer reported late or missed. Each thread keeps its own
  baseline and seen-failure state, so a second watch or a re-watch neither hides
  a change another watcher has not seen nor repeats one it has, a new watch
  starts from the current state, and it never clears a rate-limit pause the
  poller recorded. A failure wake now fires only for a failing check that was not
  already failing, so a re-run that passed is not reported as a new failure. When
  the forge does not report the account's login, the watch skips comment and
  review triggers rather than treating every author as someone else, and the
  linked-items panel says so. A damaged `linked_at` in the link journal is an
  error instead of being replaced with the current time. The badge popover is
  keyboard reachable, and its rows say what they do instead of showing an icon
  for the opposite action.

- **Composer drafts survive recall, two tabs and a full quota.** Sending a recalled prompt puts the
  draft that recall preserved back in the box instead of clearing it. Two tabs editing the same
  thread inside one 300 ms window no longer lose the later edit, and a tab whose queued write was
  superseded shows the text that actually won. A storage event carrying a corrupt value re-reads
  the key first, so a value repaired in the meantime is kept, and a write that failed on a full
  quota no longer counts against the 200-draft cap and evicts stored drafts. Drafts for a
  `local-thread-*` id stay in memory and move to the real thread id once the daemon returns it;
  temporary ids are never persisted. The empty-inbox Start a thread box now keeps its draft per
  host and folder like the New thread dialog. The file walk checks its ignore list before the
  depth cap, so a deep `node_modules` no longer marks the index truncated; `@` stays closed after
  a decomposed accent (`e` + U+0301); switching workspaces clears the picker instead of flashing
  the previous workspace's files or claiming the new one is empty before its index lands; and the
  flip-below fallback uses the caret line's measured height. The dead single-blob draft migration
  was removed: no released build wrote that format.
- **The empty-inbox Start box starts from what is on screen.** Pressing Start — clicked or
  reached with Tab — blurs the folder field on the way to the button, and that blur used to swap
  the task box to the typed folder's draft before the send; Start now carries the visible task to
  the folder as typed. The box also restores the folder and draft last used on the host, instead
  of always opening on `~/code` and ignoring them. The automatic first-project choice is not
  remembered as the last folder; it shows that folder's draft, and text typed while it is on
  screen is saved with that folder, so a reload brings back the same folder and text. It is
  skipped while the box holds unsent text, and a typed folder that already has its own saved
  draft keeps it: the keystroke stays with the slot it was typed in rather than replacing text
  nobody is looking at. When Start loses focus without being pressed and focus leaves the
  composer, the folder field's skipped commit runs then, so the box shows that folder's draft
  before the next keystroke can land anywhere. The box is blanked only when the draft it sent was
  actually cleared and it is still on the slot it sent, so a Start that finishes after the person
  switched folders leaves that folder's draft in the box and in storage; it re-reads the slot when
  the New thread dialog closes or another tab writes it, so the dialog's text appears in the inbox.
  In the composer, `↵` in the `/` menu runs the command ranked for the query on screen
  (and keeps the text when nothing matches), never a row left from a menu whose trigger the same
  keystroke replaced, and a recall made while a recalled prompt is sending
  stays on screen instead of the draft recall had preserved. A thread whose create fails no longer
  leaves the text typed into its optimistic box behind under the temporary id.
- **Preview follow-ups from the HTML preview review.** A descriptorless `srcset` candidate followed
  by a comma (`data:image/png;base64,AAAA, local.png 2x`) no longer swallows the candidate after
  it: the trailing comma ends the candidate, so the workspace image is inlined or removed and
  reported like any other. The 10 MB budget now covers the whole serialized document — the trusted
  doctype and CSP prefix, the bridge script and the markup generated for each insertion are
  reserved — so a near-cap page renders with its excess asset skipped instead of failing as too
  large. The "update Android System WebView" notice appears only when the shell reports an Android
  WebView without document-start script support; on desktop, or on Android where that feature
  exists, a missing bridge message (for example an unterminated comment that swallowed the bridge)
  shows a plain "preview scripts didn’t start" note with Reload. The ready-message deadline scales
  with the prepared document instead of a fixed 800 ms, so a big page is not mistaken for blocked
  scripts. Every held workspace watch is re-sent on a replacement connection by workspace, so
  retaining a second workspace before the new client is ready no longer leaves the first
  unwatched. The frame-limit choice is covered by end-to-end reads over a plain and a secure
  connection, and the shell now returns only the frame URL so one preview token — the one already
  written into the document — is used everywhere.
- **Preview: the budget, Reload and the Android capability check are honest.** The 10 MB budget
  now charges the bytes the builder itself adds: the `target`/`rel` an anchor rewrite appends, the
  quotes and escaping that a rewritten `img`, `source`, `video`, `svg` or style-bearing tag grows
  by, and the backslash that escaping `</script` or `</style` adds to inlined text. A near-cap page
  with many rewritten links renders with its excess image skipped instead of failing as too large;
  an anchor that cannot pay for its rewrite keeps its original tag. Reload re-asks the shell for the
  preview WebView's capabilities — including from the Android notice, which now has its own Reload
  — so updating System WebView clears the notice without closing the tab. The capability command
  runs off the main thread, and a failed or unparseable WebView version is reported as unknown and
  treated as unsupported, showing the generic "preview scripts didn’t start" note with Reload
  instead of defaulting to supported. See [docs/ux.md](docs/ux.md).
- **A first connect no longer calls its own handshake history.** `since_seq: null` makes the daemon
  send no replay, so every frame held between `hello` and the subscribe answer is live news, even
  when its sequence already sits at or below the journal head named by the answer. Only a resumed
  subscribe tags frames at or below its boundary as replay. This is what lets an approval that
  arrives during a first handshake notify.
- **A pinned or hand-moved thread still alerts when its turn fails.** `placed_by_user` is also set
  for the Working pin and a manual move to Working. Those are per-thread overrides, not a finished
  turn, so only a Done transition is attributed to the placement; a failure that raises its hand
  while the thread is pinned now notifies as it should.
- **Refreshing the thread list keeps live completions.** The notifier keeps the last streamed
  summary per thread apart from list snapshots. A routine refresh only adds threads the stream has
  not named yet; it never replaces a baseline or forgets a `turn_completed` that arrived live, so a
  list that answers Done before the completion and its upsert cannot swallow the finish.
  Remembered completions and baselines are re-seeded only when the stream recovers (a reconnect),
  because that is when the list may be healing a real gap.
- **An older relay's ignored `?linked=true` no longer becomes this device's linked presence.** The
  relay now marks a filtered machine list with `x-h4rn-machine-filter: linked` (and exposes it to
  browsers). A client that sees no marker treats the list as unsupported, keeps its presence rows
  off and says the relay is too old, instead of announcing hosts on the whole account.
- **Presence identifies the connected machine by the peer the transport reached.** A relay link
  names the machine pairing recorded from `machine_devices`; a direct connection uses the connect
  machine the daemon reports in `hello` from its own signed-in session. Neither comes from the
  account's device rows, where a paired client's `machine_id` is empty and a daemon device's row
  names a different thing. A verified machine keeps all of its hosts online, including WSL
  siblings, because the transport reached the machine rather than one row of it. The local host's
  name is only the fallback when there is no id; it matches one host, so working in one WSL
  distribution does not mark the Windows host or its siblings online. A name shared by two
  machines matches neither, so a new same-named machine cannot announce the one in use offline.
- **A failed tab move leaves no placement note.** The notifier hears about a manual move into Done
  or Settled only after the daemon accepts it, so a rejected move cannot spend a remembered live
  completion.
- **Open at login shows the real OS state.** The row draws no switch while the plugin is being read
  (instead of a make-believe off), and stays hidden when the shell has no autostart plugin rather
  than offering a switch that cannot work.
- **A browser `Notification` constructor that throws is reported once.** Permission revoked between
  the check and the constructor, or a context that forbids notifications, no longer throws again
  for every message: the channel logs the first failure and then degrades quietly for the page.
  Settings reads the same page state, so it can say notifications stopped working on this page
  (reload to try again) without confusing that with an OS permission.
- **The Host offline row waits for the first account answer.** Settings no longer flashes the "no
  linked host" explanation before the relay has had a chance to say what is linked.
- **A failed linked-presence fetch no longer reads as an old relay.** Whether the relay honours
  `?linked=true` is tri-state: unknown until a successful answer arrives, `false` only when that
  answer lacks the filter marker. A failed first fetch keeps it unknown, so Settings hides the row
  instead of telling the person to update a relay that may be current, and a cached sign-in that is
  `signed_in` before `refresh()` answers waits the same way.
- **A machine this client is connected to is never announced offline.** The connected machine is
  the peer the live transport actually reached: the relay link's machine, or the connect machine
  the daemon reports in `hello` from its own signed-in session on a direct connection. The
  account's device rows are not consulted, because a paired client has no machine id there and a
  daemon device's row names a different thing. The local host's name is only the fallback, and a
  name shared by two machines now leaves those hosts out of presence entirely instead of feeding
  them the relay's answer. Adding a second same-named machine can no longer raise an offline alert
  for the first, and every host of a verified machine — including WSL siblings — stays online
  while the transport is up.
- **A live frame queued just behind the subscribe reply still notifies.** The journal head named by
  the reply is kept as an acknowledged cursor for the next reconnect, separate from the position of
  frames actually delivered. A first-connect approval that reaches the socket after the reply, with
  a sequence the reply's head already covers, is therefore delivered as live news instead of being
  deduplicated away.
- **A failure alerts even when the thread was already moved to Done.** The turn's own live
  completion is the signal, independently of where the tab sits: a person who moves a running
  thread to Done still hears that its turn failed, while a manual move with no new failure stays
  quiet. One failure is announced once per turn, whether it arrives from the outcome or from the
  summary's raised hand. Token and turn limits stay with the summary, since the daemon may resume
  from them.
- **A list refresh that answers Done first no longer swallows a live completion.** The last
  streamed summary is kept per thread independently of list snapshots. Whether the list replies
  before or after the completion, its Done placement is never adopted as the baseline for a thread
  the stream has spoken about, so the live upsert that follows is still the endpoint the finish
  announces.
- **A failure waits for its thread to be known.** A live failed turn can arrive before any summary
  names the thread. The alert now waits for that summary, keeping the failed turn's outcome by turn
  id: a queued turn that starts in the meantime does not erase it. An ordinary thread still gets
  its failure, while a subagent child's pending failure is cancelled because the parent mirrors
  the moment. A first-connect child failure therefore stays quiet instead of alerting on a thread
  the notifier cannot yet place.
- **A browser notification failure is one page state.** Settings and delivery share the fact that
  the `Notification` constructor stopped working on this page. Settings says notifications stopped
  working there and need a reload, separately from the OS permission, which is still reported as it
  is; before, only the notifier knew, and Settings could only offer the OS-blocked sentence.
- **Open at login keeps real read failures visible.** The toggle is hidden only for the confirmed
  missing-plugin or missing-command answer from the shell. Any other failure — including a
  capability denial from a plugin that is installed — keeps the row and shows an error line
  instead of pretending the setting does not exist. The reason belongs to that row, so changing
  the tray setting or anything else on the page does not erase it.
- **An oversized filesystem response no longer closes the paired session.** JSON escaping of
  quotes, backslashes, newlines and control characters can push a 400 KiB text read past the
  secure transport's 512 KiB frame, and the transport answers an oversized frame with
  `FrameTooLarge` by closing the session. The daemon now measures the serialized response with
  headroom and answers a text or base64 read with a typed `content_omitted: too_large` /
  `bytes_omitted: too_large` and an honest hint, and the response path keeps a last guard so no
  filesystem response can exceed one frame. Copy and docs say 400 KiB is a read bound rather than
  a promise that every file under it opens, and the too-large message uses one unit (KiB) for the
  file size and the limit.
- **Workspace watches survive a connection restart.** Signing in, pairing, switching machines or
  recovering from offline replaces the transport client, and the file watcher's held watches were
  tied to the old client instance, so live reload stopped until a view was remounted. The counts
  and owners now live outside the client, and every held watch is re-sent on the connection that
  replaces it, after a transport reconnect and on a new client's first ready notice.
- **The mobile shell's Rust tests are compiled on the host.** The Android and iOS CI jobs build
  for their own targets, so the mobile crate's unit tests (the preview store and its origin) were
  never compiled. The Linux job that already installs Tauri's WebKitGTK packages now runs
  `cargo check --tests` for `apps/mobile/src-tauri`.
- **A parked prompt survives a shutdown while the ledger cannot be read.** If the startup ledger
  read failed after a parked prompt was restored, a shutdown used to settle that turn and erase the
  saved prompt while the resume schedule stayed armed; the next launch then ran the policy's
  "continue" instead of the person's message. The parked turn is now left alone until the schedule
  is resolved.
- **A resume retry no longer undoes a newer schedule.** A retry that reads the ledger can race a
  newer limit that arms another schedule, and it used to write the older reset and schedule id back
  onto the thread. The retry now keeps the newer pause (and the prompt it holds) and only fills in
  details for the schedule the thread already names.
- **A ledger that stays unreadable no longer rewrites the inbox every tick.** Retries now wait from
  one second up to a minute, and only threads whose restored state actually changed are
  re-published, instead of clearing every thread's cached summary on every tick.
- **A prompt is no longer left waiting behind a resume the person cancelled.** If the startup
  ledger read failed and its retry had already read a resume schedule when the person cancelled it,
  the retry used to attach that cancelled schedule to the restored prompt; nothing could ever fire
  it. The retry now re-reads that one schedule before attaching it, and releases the prompt to run
  instead when it is gone.
- **A system clock change no longer delays a resume retry.** Retry waits are measured on a
  monotonic clock, so moving the clock backwards cannot stretch the wait past its cap.
- **A resume check that cannot re-read one schedule is retried.** The startup pass could read the
  schedule list and the limit history, fail on the per-schedule re-check that confirms a restored
  row, and then never retry: the thread's pause stayed unnamed and a restored prompt could wait
  forever. Any partial failure now leaves the resync unresolved, so the ticker runs the pass again
  and the due schedule fires.
- **A cancelled pause no longer releases a prompt it never held.** Cancelling an idle thread's
  schedule after a retry had snapshotted it — or sending while an older pause is armed that does not
  hold the pending turn — used to record a release and flip the thread to Thinking even though
  nothing was parked. Now only a prompt that is really parked (a pending turn whose prompt is saved
  on the thread row) is released; a stale pause is dropped without a release or a phase change, and
  a cancel that already released the prompt is not released twice.
- **Forge errors never repeat the account's own credential.** Every client now
  redacts the configured token verbatim before an error leaves it or reaches a
  log, including a token quoted in a JSON error body, a percent-encoded copy
  from a URL and the Base64 Basic credential Azure DevOps can echo back. Every
  copy goes, whichever hex case and whichever spelling: the plain value plus an
  uppercase-escaped and a lowercase-escaped copy in one body all disappear.
  Nested JSON error details are redacted as decoded strings before they are
  serialized into the message, so a credential containing a quote cannot
  survive as a JSON-escaped value, and the escaped spelling is matched as a
  second layer. Object keys are redacted as well as values (a credential used
  as a key cannot slip through a serialized `error` object), and a JSON body
  with no `message`, `error`, `detail` or `errors` key is serialized from the
  redacted decoded value instead of echoing the raw body, so no `\/` or
  `\u00xx` spelling survives. Matching normalizes the text once and reads every
  match offset from that normalised copy, so a body that echoes a credential
  thousands of times is redacted in one linear pass. The configured secret is
  removed before the pattern-based token pass, which stays as a second layer.
- **Azure DevOps reply ids are parsed before they are used.** A reply's thread
  id goes into the request URL and its comment id into the JSON body; both must
  be positive 32-bit integers, and an invalid one returns `InvalidRequest`
  without sending a request.
- **A `DefaultCollection` Azure DevOps checkout finds its account in the UI.**
  Account matching applies the daemon's alias rule
  (`https://acme.visualstudio.com` equals
  `https://acme.visualstudio.com/DefaultCollection`, host case, the segment's
  letter case and trailing slashes ignored), so Open PR works whichever
  spelling the remote uses.
- **GitLab merge requests report their real line totals.** `get_pr` already
  summed the `/changes` diffs; it now counts added and removed lines by their
  first character inside a hunk (content that itself begins `+++` or `---`
  counts) and marks the totals known so the UI and the agent handoff show
  them. A truncated answer (`overflow: true`, or a change marked `collapsed` or
  `too_large`) leaves them unknown instead of reporting a partial sum.
- **Every pull-request tab recovers on its own.** The detail, comments, checks,
  diff and commits load independently, and each tab has its own loading state
  and Retry: a quiet “Loading…” fills the tab while its request is in flight
  instead of a “did not load” or empty state, Retry re-runs only that tab's
  request while the PR header, checks and the rest of the detail stay on
  screen, and a live checks update clears a failed Checks load. A live update
  also wins over a checks request that was already in flight: its late answer,
  success or failure, describes an older snapshot and no longer replaces what
  the daemon pushed. An error still stays inside its own tab.
- **Azure DevOps missing collections are errors, not empty answers.** A 200
  without `threads` or `changeEntries` is a parse error, while an explicit
  empty list stays empty; a missing `changeEntries` leaves
  `changed_files_known` false rather than reporting zero files.
- **Azure DevOps links and diff totals are correct for unusual names and
  content.** The browser-URL fallback percent-encodes the project and
  repository segments (a repository named `release%20notes` no longer links to
  `release notes`), and a file's totals count added or removed lines whose
  content starts `+++` or `---` instead of mistaking them for file headers.
- **A literal `%` in an Azure DevOps project or repository name works.** Azure
  returns decoded names, so `release%20notes` is a name, not an escaped space.
  Shared validation accepts it and every segment is percent-encoded before it
  enters a request or browser URL (`%` becomes `%25`), while the checks that
  keep a segment a single safe path step still reject separators and `.`/`..`.
- **The composer's phone sheet stays inside the keyboard, and the panel sheet takes focus.** The
  `@` sheet now ends at whichever comes first, the composer or the visible viewport's bottom, so no
  row hides under an open keyboard when the composer itself sits below it. When less than the header
  plus one row fits above, it covers the composer inside the visible viewport instead of collapsing
  to nothing. Opening Changes or Subagents with `/` moves focus into the panel sheet, so typing no
  longer edits the draft behind it. `@` no longer opens after a Unicode letter (`café@src`), and a
  workspace with exactly 3,000 files is a complete index, not a truncated one.
- **The composer's menus trust the caret and the query in front of them.** `↵` and `Tab` accept
  only rows ranked for the text on screen, so pressing Enter inside the old 120 ms debounce cannot
  insert the row for the previous query. The `@` button separates a new mention from the words on
  both sides of the caret (`Review this part` → `Review @README.md this part`) and completion never
  glues a path to the following word. A quoted mention no longer pairs its opening quote with one
  on another line, so a finished `@"…"` on the next line stays inert. The popover anchors to the
  actual selection (not the end of the token) and copies the textarea's computed styles under CSS
  property names, so its mirror measures the caret correctly in Chromium. The file walk spends its
  250-listing budget on failed folders too, limits each batch to what remains, and stops adding
  files the moment the 3,000 cap is hit; the partial-index note sits beside the footer instead of
  scrolling away with the list. On a phone the sheet is sized to the visible space above the
  composer (visual viewport and keyboard included), keeping its header and Done on screen with an
  expanded composer, and a `/` command that opens a dialog or sheet keeps focus there instead of
  pulling it back into the textarea.
- **The composer's `@` picker and `/` menu hold up on a phone and at the edges.** The phone file
  sheet no longer inherits the shared bottom-sheet placement and covers the composer: it sits above
  the input it belongs to. On a phone, `/` → Changes and Subagents open the phone panel sheet on the
  matching segment instead of calling the desktop panel action, like the header button does. `@`
  now opens after any non-identifier character (`(`, `[`, `{`, a quote, a comma), not only after
  whitespace, and the `@` button inserts a separating space on either side of the caret, so the
  menu no longer dies on the next keystroke. The caret popover measures itself and
  clamps to the viewport, moving left and opening below the caret when there is no room above.
  The file index now reports the caps it hit — a truncated listing, 3,000 files, 250 folders or
  8 levels — and the menu says “Showing the first 3,000 files.” instead of a bare “No files match”.
  Every option has an id, `↑`/`↓` scroll the highlighted row into view and the textarea names it
  with `aria-activedescendant`.
- **The composer's file list tells the truth when the workspace cannot be fully read.** A folder
  that fails to list makes the index partial, so the quiet “Showing the first … files.” note beside
  the footer appears instead of claiming no other file exists; if the workspace root itself fails,
  the picker shows that error rather than “No files in …”. The phone `/` menu no longer offers
  “Open the IDE” (the phone shell has no IDE view to open), the phone sheet's Done button dismisses
  it exactly like `Esc`, and `⇧↵` inserts a newline even while the `@` list is open. A quoted
  mention (`@"path with space"`) is scanned as one token on one line: the picker keeps filtering
  while its closing quote is missing, does nothing inside a finished mention, and completes it
  without doubling or dropping the quotes. The caret popover also follows the caret line when the
  textarea has scrolled.
- **Large Azure DevOps pull requests load within the page deadline.** Azure needs file contents to
  build a diff, so a 30-file page could not finish inside the UI's ten-second budget once the
  account's local request allowance ran out. A diff page now holds at most eight files (eighteen
  requests in the worst case), a file whose change keeps its bytes (a pure rename, branch or merge)
  downloads nothing, and the existing per-request cache still avoids a duplicate blob.
- **Azure DevOps checks no longer flip to passing.** Statuses are filtered to PR-level rows and the
  current iteration only, so a failure from an earlier push cannot outlive the code it tested.
  Policy evaluations stay distinct by evaluation and configuration id: an approved optional policy
  and a rejected blocking policy that share a display name are two rows, and the rejection keeps the
  PR failing. A policy outcome still wins over a status of the same name.
- **Azure DevOps no longer reads `undelete` as a deletion.** Change types are matched as exact
  comma-separated tokens (`rename, edit`, `undelete`, `sourceRename`) instead of by substring.
- **Azure DevOps diffs keep line endings and empty files.** The local patch builder keeps `\r\n`
  terminators, emits `\ No newline at end of file` where one side lacks a final newline, and uses
  `/dev/null` only when the path is absent on that side, so an existing empty file is not shown as
  new or deleted.
- **Bitbucket Cloud lists no longer repeat rows.** Author, reviewer and source-branch filters use
  the documented server-side `q=` language (reviewer rows also request `fields=+values.reviewers`),
  so page two resumes where page one ended. The GitHub-style `x-oauth-scopes` header is no
  longer read as a Bitbucket scope list, and a diffstat whose five-page cap is reached reports the size as
  unknown instead of as a partial total.
- **Remote detection keeps other forges' URL handling.** Azure DevOps keeps the strict
  percent-decoded path rules; every other forge still resolves a path with an empty segment the way
  it always has (`https://gitlab.com/team//repo.git`). Azure base-URL errors never echo the input,
  which can carry a secret in its path.
- **Bitbucket Cloud recognises its SSH host.** `git@ssh.bitbucket.org:workspace/repo.git` and
  `ssh://git@ssh.bitbucket.org/workspace/repo.git` resolve to the `https://bitbucket.org` account,
  like the web and `bitbucket.org` SSH forms.
- **Azure DevOps checks fail closed.** If the iteration, status or policy-evaluation request fails,
  the checks request now fails instead of reporting the green rows as passing; a branch gate that
  could not be read is never a pass.
- **Azure DevOps fork pull requests read the source side from the fork.** When a PR names a
  `forkSource.repository`, the old side comes from the target repository and the new side from the
  fork, where the source commit lives. A 404 for a side the change says exists is an error rather
  than a silently invented addition or deletion.
- **Azure DevOps checks need both collections.** A 200 whose status or policy body lacks its `value`
  collection is now an error instead of zero rows; a valid `value: []` stays empty. Half an answer
  can no longer read as a pass.
- **Bitbucket Cloud follows the cursor it is given.** The PR list carries the same-origin `next` URL
  forward as the next page instead of rebuilding `page=N`, so an opaque cursor keeps its filters and
  pages do not repeat. Learned cursors are sparse and bounded (the 64 most recent), and a page with
  no learned cursor falls back to the documented `page` parameter, so a distant page never
  allocates memory in proportion to its number.
- **Bitbucket Cloud Mine and Review requested match the account uuid.** The filters use
  `author.uuid` and `reviewers.uuid` from `/user`, as Bitbucket documents, instead of a nickname or
  display name that two people can share (or that a token may not report). Workspace, project and
  repository access tokens have no user identity, so those two filters say “unsupported” with that
  reason instead of showing an empty list.
- **Bitbucket Cloud reads `inline.outdated`.** A line-anchored thread is outdated when its root
  comment says so; a file-level comment stays not outdated.
- **Redaction finds tokens wherever they appear.** Atlassian and GitHub/GitLab token values are
  removed next to quotes, colons, commas and brackets, including inside a quoted JSON error body,
  instead of only at the start of a whitespace-delimited word.
- **Azure DevOps pull requests keep a browser URL.** A response without `_links.web` falls back to
  `<repository.webUrl>/pullrequest/<id>`, or to the base URL, project and repository, instead of an
  empty link.
- **Line counts are only shown when the forge reports them.** Azure DevOps (and GitLab) report no
  PR-wide totals, so `line_counts_known` is `false` and the agent handoff says the counts are
  unknown instead of “+0 −0”. Bitbucket sets it once the diffstat was read in full.
- **A legacy `DefaultCollection` remote finds its Azure DevOps account.** An account added as
  `https://<org>.visualstudio.com` matches a remote that spells
  `https://<org>.visualstudio.com/DefaultCollection`, and the other way round.
- **Bitbucket Cloud base-URL errors never repeat the input.** A non-root path is rejected with the
  same fixed wording Azure DevOps uses, and `ATATT…` Atlassian API tokens are redacted from error
  messages like `ATBB…` already was.
- **Honest Bitbucket Cloud counts and anchors.** A failed or capped diffstat leaves the changed-file
  count and line counts unknown (`changed_files_known` and `line_counts_known` false) so the PR
  header shows “—” instead of “0”; the comments page reports `has_more` only when the last page it
  read linked a `next` page.
- **The Bitbucket token form says Pull requests: read and write**, matching the documented scopes,
  and with several detected Bitbucket checkouts it lets the person choose which repository proves
  an access token (the first is used by default).

- **A second launch hands its deep link to the running app.** Launching h4rn while it is already
  running (including from a hidden tray) used to focus the window and drop the `h4rn://` link that
  started the second process. The single-instance plugin now has its `deep-link` feature, so it
  passes the second launch's arguments to the deep-link plugin before the focus callback, and the
  running window opens what the link names.
- **The machine this client is connected to is always online.** The relay mints its own machine and
  host ids when a machine registers, so its `MachineHost.id` never equals the id `hello` reports
  for the local host. The notifier compared those ids, decided its own working host was offline,
  and could announce a host the person was actively using. It now names the connected machine from
  the peer the transport actually reached — the relay link's machine, or the connect machine the
  daemon reports in `hello` from its own signed-in session on a direct connection — and falls back
  to `hello`'s local host name through the daemon's host list (the same pairing the sidebar uses,
  case ignored) only when there is no such id and exactly one linked machine owns a host of that
  name. A verified machine keeps all of its hosts online, including WSL siblings; two machines
  sharing a name match neither, so neither can mask the other or be announced offline while the
  transport is talking to it.
- **A first-connect subscribe is replay-free whatever its success answer looks like.** An older
  daemon may answer a live-edge subscribe with the protocol's plain `{type:"ack"}`, or with
  `subscribed` and no boundary. Both are successful acceptances of `since_seq: null`, so the
  approvals that arrived while the handshake was open are delivered as live news instead of being
  tagged as history; a resumed subscribe that gets the same answer still treats its held frames as
  replay.
- **Another client's manual move to Done is not reported as "Finished".** The daemon's thread
  summary now says whether the person placed the thread in its tab (`placed_by_user`). A notifier
  that still remembers a live completion for the thread stays quiet when the Done summary it sees
  came from a manual move on another client, and a local pin toggle no longer counts as a
  placement.
- **Approvals and finished turns no longer wait for the host-presence request.** A due approval or
  finished-turn message is delivered as soon as the OS permission allows; the relay request that
  re-checks a due host-offline alert runs beside it. A queued approval is taken out of the queue
  only at delivery, so an answer that arrives while the message is waiting cancels it. If the
  permission query throws, nothing is dropped: the same drafts are re-queued and retried after a
  short delay instead of a tight timer loop.
- **The linked-machine presence request is signed over its pathname.** Connect verifies the DPoP
  proof against `parts.uri.path()`, which excludes the query string, so signing
  `/v1/machines?linked=true` was rejected with 401 and took the whole account and machine refresh
  down with it. The client now signs `/v1/machines` and still fetches with `?linked=true`; a
  presence failure falls back to an empty linked list instead of aborting the refresh.
- **Local ACP agents: credentials stay off view-scoped devices.** `ListAcpAgents` now masks every
  environment value and omits the literal argument list, which can also carry a secret; the edit form
  reads the real configuration through a new admin-scoped `GetAcpAgent`. The last successful probe's
  models, modes and version are stored and returned to every device, so the model picker no longer
  needs to start the agent.
- **Local ACP agents: absolute, same-file resolution and fresh restarts.** A configured command now
  resolves to an absolute executable before the child starts (relative `PATH` entries are ignored;
  Windows `.bat`/`.cmd` are refused), so detection, `Check` and launch name the same file. A stored
  session id is replaced by a fresh session when the agent does not advertise `session/load`, and a
  thread's stored id is cleared when its agent's command line or effective working directory changes
  — in the thread itself, so a start that fails before the agent opens a session cannot leave the old
  id to be replayed by the next attempt. Plans are forwarded and shown in the turn as a quiet
  checklist, ACP v1 `configOptions` supply model and mode choices, and a view-only model picker shows
  the last probe or its error instead of spinning.
- **Local ACP agents are not a startable harness by themselves.** Host summaries and the new-thread,
  quick-start and delegate pickers no longer offer the bare `acp` kind, so no request can create an
  ACP thread or subagent without an instance; the daemon rejects both paths explicitly. Delegating
  from an ACP thread starts the child on the fallback harness's own default model instead of sending
  it a model id only the ACP agent knew.
- **Antigravity is unchanged by the shared ACP runtime.** Its non-`auto` default-model aliases are
  case-sensitive again, its "Antigravity stopped the turn" / "Antigravity is requesting permission"
  wording is back, its unknown-model error still says "the account offers", and the UTF-16 attachment
  test covers the shared prompt builder.
- **ACP agent form saves and checks line up with the daemon.** Instance ids are capped at 64
  characters, the form accepts either platform's absolute path form (`/dir`, `C:\dir`, UNC) because
  the daemon's platform decides, and the display-name cap counts characters rather than bytes on both
  sides. Explicitly added empty arguments are kept, and `Check` stays available and refreshes the
  list after the binary is installed. Any edit clears the cached version, a probe whose configuration
  changed while it ran stores nothing, a failed probe leaves the last good models in place, and an
  invalid entry loaded from `acp-agents.json` is dropped with one log line instead of failing at
  spawn.
- **Local ACP agents: a probe is one conversation, and editing one never loses work.** A probe whose
  configuration changed while it ran now reports a conflict instead of success, its answer is
  discarded by the client even if it arrives after the edit, and the picker never starts a second
  probe for an agent already handshaking. A probe also answers on its own task, so an agent that is
  slow to start no longer holds the connection: other requests on the same socket keep answering
  while the handshake runs. A probe answer that carries the agent's own error falls back to the
  daemon's cached models instead of emptying the picker. The delegate dialog's erased task, summary
  and budget survive a parent summary refresh while the dialog is open, and the environment editor
  stacks its name, value and Remove controls with 44 px targets on a phone. A plan step that is in
  progress now carries a neutral mark rather than the accent: blue still means the person is needed.
- **Local ACP agents: the method the agent actually advertises.** `session/resume` is no longer read
  as `session/load` support: an agent that advertises only resume is continued with
  `session/resume`, one that advertises load replays with `session/load`, and one that advertises
  neither starts a fresh session. A generic agent that advertises both a legacy `models`/`modes`
  catalogue and v1 `configOptions` now uses `configOptions` and selects with
  `session/set_config_option`; Antigravity keeps its own account catalogue. A command-line
  fingerprint is structured (JSON), so an edit from no arguments to one empty argument starts a new
  session instead of replaying the old id. Two entries with the same instance id in
  `acp-agents.json` keep the first and drop the second with a warning.
- **Local ACP agents: one answer for the catalogue, the resume and the process.** `Check` now reads
  the same v1 `configOptions` catalogue a thread start selects from, so the picker no longer offers
  legacy ids the agent would reject, and the model stays `default` until you choose one. The client
  waits 45 s for a probe, covering the daemon's 30 s exchange plus its shutdown grace, instead of
  abandoning it at the default 10 s. A `session/resume` or `session/load` reply that names no catalogue keeps the thread's saved
  model and mode and still sends the prompt. A load's replayed history is consumed before the new
  turn, so a conversation longer than the event queue no longer stalls the load and the old messages
  are not shown twice. A probe edited while it ran reports the same conflict whether it succeeded or
  failed, and the Check control stays busy until the original probe settles, so an edit cannot start
  a second one. The resume fingerprint and the launch now come from one resolved configuration, so
  an edit in between cannot hand the new command the old session id. The new-thread mode picker
  offers only modes h4rn can map onto the agent's advertised ids and otherwise says
  **Mode is managed by the agent**; a fixed working directory is shown before Start and becomes the
  thread's workspace for Files and Changes.
  presence failure keeps the last known linked list (empty before the first successful fetch)
  instead of aborting the refresh.
- **Closing a terminal ends its background jobs.** With job control, `sleep 1000 &` runs in its own
  process group, so the old group-only signal left it running after the shell was gone. Closing a
  terminal now sends SIGHUP to the shell's own process id, waits for it to forward the hangup, keeps
  the grace period after SIGTERM so cleanup handlers can run, and only then sends SIGKILL to the
  shell's process group after `child.kill()`. The hangup uses the spawned child's pid, not the
  foreground group cached from `tcgetpgrp`, which a job started during shell startup can own. A
  `nohup` job and one that moved itself into another session with `setsid` are left alone. The wait
  after the hangup ends as soon as the shell exits (bounded at two seconds), so a loaded machine no
  longer needs a fixed pause long enough for the shell to forward it; the two-second wait now runs
  only when a hangup was actually delivered, so closing a terminal on Windows does not pause. If the
  close wait reaped the shell, it captures the status under the child lock and the reader thread
  reads it under the same lock order, so the exit report keeps that status instead of reporting
  `-1` from a second failed wait. Closing no longer waits on the child handle: the hangup wait only
  tries its lock, so a shell that hit PTY EOF first (and is being reaped by the reader thread) can
  no longer hold the close past its two-second bound; TERM and KILL still go out on schedule, and
  the session keeps a cloned child handle that terminates the shell even while the reader thread
  holds the child in `wait()`, which is the only way a Windows console ends when its handle is
  busy. A handle kill that fails falls back to the same cloned handle, so a console that refuses
  the first termination still ends without the child lock. Once the close wait has reaped the shell,
  the pid-based fallbacks are skipped: a failed handle kill no longer sends SIGHUP or SIGKILL to a
  pid that may already belong to another process. The Windows handle kill still runs, because it
  owns a duplicated process handle rather than a bare pid. The Windows close test now also waits for
  the exit report, so a leaked blocked reader fails it instead of passing on the child handle alone.
  The close path drops both PTY ends: a killed Windows ConPTY client leaves the pseudoconsole open,
  which would keep the reader thread blocked and the session alive, so closing the master ends the
  console, closing the writer releases its input pipe, and together they release the reader and let
  the exit report run.
- **Only one attached viewer answers terminal queries.** Two xterm instances each answered device,
  cursor and colour queries, so a shell with a desktop and a phone attached received duplicate
  replies. The UI now marks xterm's own answers to just-asked queries with the output chunk that
  carried the query's first byte and the query's index among the queries that start in that chunk
  (one chunk can ask several questions and xterm answers each separately), and the daemon writes
  each distinct answer once from any viewer. Numbering by the starting chunk makes the identity a
  property of the output stream: two viewers name the same answer the same way even when their
  chunks arrive in a different order, and a viewer whose attach snapshot already contained the
  query's first byte simply never saw the query. The scanner that reads a sequence across a chunk
  boundary now follows xterm's own parser, so a parameterless DA1, DA2 or DECRQSS query keeps the
  chunk its ESC came in instead of falling back to the chunk that finished it: an empty parameter
  list is `[0]`, an empty sub-parameter is `-1`, values clamp the way xterm clamps them, ESC starts
  a new escape in every state (abandoning a CSI, ending an OSC, DCS or string first), and CAN or
  SUB cancels to ground, so a sequence xterm threw away is never matched against a later hook. The
  C0 controls xterm executes inside escape, CSI and DCS entry/parameter states (0x00–0x17, 0x19 and
  0x1c–0x1f) execute in place rather than becoming parameters, and DEL is ignored there. The scan
  runs on decoded code points with one streaming UTF-8 decoder, so the C1 controls work as they do
  in xterm (U+009B CSI, U+0090 DCS, U+009D OSC, U+0098/9E/9F strings, U+009C ST, and the rest back to
  ground) and a 0x9c byte inside a multi-byte character is never mistaken for ST, even when the
  character spans two chunks. A code point split inside its UTF-8 bytes is named by the chunk that
  carried its lead byte, so a C1 opener sent as `C2` | `9B` belongs to the chunk with `C2` even
  though xterm only decodes it when `9B` arrives, and invalid bytes are discarded exactly as xterm
  discards them (a wrong continuation drops the sequence; no replacement character is invented), so
  a malformed payload cannot stop a carried query from matching its hook. An OSC identifier counts
  only when every character before the first `;` is an ASCII digit, as xterm's `OscParser` aborts
  `10x`, ` 10` and `+10` at the first non-digit. `term.reset()` keeps xterm's escape parser and
  UTF-8 decoder, so a resync snapshot continues a sequence or character that was open before it: a
  chunk that ends inside `OSC 10;?` or `DCS $ q m` is completed by the snapshot's leading bytes and
  keeps the chunk that carried its first byte, the same identity the viewer that saw that chunk raw
  gives it. Only the record of queries from before the snapshot is cleared, and only when the
  snapshot chunk really starts parsing: xterm's write buffer parses later, so an output chunk applied
  just before the snapshot still names its answers by its own chunk, and ordinals for a chunk this
  viewer already parsed survive so a query completed by the snapshot keeps its place. A viewer that
  stalled before a
  chunk and caught up
  later therefore cannot write a second answer for a query another viewer answered in the meantime.
  Only exact duplicates and positions at or below the evicted high-water mark are dropped; a reply
  for an older position that has not been answered yet is accepted, because it can only rescue a
  pending query. A reply naming output the daemon never sent to that viewer is ignored, so a bogus
  position cannot suppress a real answer, and acceptance and the PTY write happen under one lock so
  accepted replies cannot reach the shell out of order. A viewer may claim any position it was sent
  as raw output, including a chunk it parsed raw before a later resync replaced it, and a position
  only inside its snapshot when no other attached viewer received that position raw: the daemon
  drops a claim only when it is snapshot-only for this viewer **and** another viewer has that
  position's bytes, so that viewer's answer is the one written. When every viewer saw the query only
  through a snapshot the claim still stands, because xterm completes it with the snapshot's bytes
  and the answer record keeps the reply count at one; the shell is never left without an answer. The
  byte-split fuzz also resyncs a lagging viewer mid-stream through a snapshot and checks that every
  answer after it keeps the identity the viewer that kept up gave it. The old per-viewer
  attach floor is gone, because there is no chunk-local numbering left for it to protect: a sole or
  resynced viewer answers its first raw chunk, and so does a positioned viewer in mixed-version mode
  after a resync. The sent bound advances only when a frame is really handed to the outbound
  channel, so a blocked send cannot let a reply name unseen output, and an ack past that bound is
  clamped, so a stale or bogus acknowledgement cannot mark later chunks free. Clients declare
  reply-position
  support when they attach with `reply_positions_v2`; the new field exists because the numbering
  changed from the ending chunk to the starting chunk, so a client that only sends the old flag is
  treated as legacy rather than having its numbers trusted. While any attached viewer does not
  declare it, every reply keeps the legacy
  single-owner rule, whichever client's reply arrives first. The owner role and the
  answered-position record are only committed once the reply's bytes reach the shell, so a failed
  write leaves neither behind, the answer can still be written by another viewer, and a bogus
  positioned claim cannot suppress the old client's next valid answer. Another legacy viewer
  attaching or detaching no longer resets the owner while a query is in flight. A stalled or
  backgrounded viewer no longer holds an owner role that blocks the others. The per-answer record
  keeps 64 recent chunks with 1024 answers each by design, and older chunks collapse to a high-water
  mark, so memory stays constant; a late reply for a chunk older than the whole window is the entry
  that ages out, so it cannot push a newer chunk out.
- **A batched colour query marks every answer it earns.** The query tracker kept at most 32 pending
  answers, so an `OSC 4` palette query with more entries left its tail looking like typed input. It
  now tracks the whole batch.
- **The client keeps reconnecting.** After the fast backoff it used to stop after twelve attempts
  and stay offline until the user pressed Reconnect. It now keeps retrying at the capped interval
  and retries immediately when the browser comes back online, the window regains focus or the
  document becomes visible. A wake in the first second of a connect attempt is ignored, so a burst
  of online/focus/visibility events does not tear down a socket that is still opening. Auth failures
  still stop, and the banner's Reconnect button stays available while it retries.
- **A Send during an idle agent's death starts a fresh agent.** When a stdout read failed or EOF
  arrived between turns, the session stayed in the slot for the bounded wait for the exit report, and
  a message sent in that window claimed it and failed on a dead write. The session now leaves the
  slot the moment its reader is known to be gone, so the message starts a new agent at once, while
  the pump still reads the old stream: the exit report publishes the death's one diagnostic row and
  arms the reset it carries.
- **A stopped turn whose transport dies ends interrupted, not with an error row.** After a cancel,
  the ACP adapter closes the transport and then reports the turn failed from its prompt task. The
  completion arm settled that as a failure with an error row even though the person had already
  stopped the turn. A failed completion on a closed transport now follows the same rule as a stream
  end on a stopped turn: interrupted, with the death's report dropped instead of published. Only a
  `Failed` report is rewritten: a turn the adapter already reported completed stays completed when a
  Stop arrives while its exit report is still on its way.
- **Each dying agent keeps its own diagnostic row and reset.** Two sessions can die between turns
  before the first one's exit report arrives — a message sent in the window replaces the dead
  session, and the replacement can die too. The pending deaths were kept in one slot, so the second
  overwrote the first and the first death's row and reset were lost. They are kept per session now,
  and each pump finalizes only its own. A reset a death already applied is also kept with it, so an
  exit report that repeats a reset after the person cancelled the resume no longer arms it again.
- **Auto-resume stays cancelled, waits for the newest reset, and covers retried writes.** A
  `LimitHit` followed by an `Exit` with the same reset, with no EOF in between, used to re-arm the
  pause after the person cancelled it; the live session now remembers the reset it applied and hands
  it to the death. When two dead sessions are waiting for their exit reports, an older one's later,
  earlier reset no longer replaces the newer one's schedule: both deaths keep their row, but the
  thread waits for the newest reset. Finally, a failed write whose session was lost still honors the
  adapter's typed limit: the retry is held behind the schedule and delivered when it fires, instead
  of running straight into the paused provider.
- **A paused requeued prompt is never stranded, and the pause belongs to the session that reported
  it.** A failed write that put its prompt back behind a typed limit left the turn Pending when the
  person then cancelled the resume or sent a message: clearing the schedule removed the only thing
  that would deliver it. Both actions now release that turn. A Send queues its message behind it,
  so the parked prompt runs first. An older session generation's delayed exit report no longer
  marks the live replacement's reset as applied, and a requeued write's pause names the generation
  that claimed the write instead of `None`. A newer generation that confirms the same reset takes
  ownership of the pause without re-arming it, so an older generation's later, earlier reset can no
  longer replace it. A firing schedule re-checks under the record lock that the pause is still its
  own before it clears anything or hands off delivery. Finally, a typed limit without a reset time
  on a requeued write waits the meter's unknown-reset backoff instead of retrying immediately.
- **A parked resume survives storage errors, restarts and unrelated pauses.** Releasing a parked
  prompt never waits on a storage write now: the fire's ledger outcome and the Send/cancel state
  write are logged if they fail, and the prompt is delivered either way, so a failed write can no
  longer leave a Pending turn with no delivery owner. A released turn is projected as running
  rather than left Rate limited: the thread leaves the paused phase and drops its limit without
  counting a second turn, so a cancelled or superseded pause shows Working and no resume time. A
  fire only acts when the record still names the schedule it claimed; a missing or different
  identity is not a match, and the failover model change now happens after that check. A pause parks
  only the prompt it was armed for, so an old agent's exit report no longer holds a replacement turn
  a Send started. Applied resets are recorded per session generation, including when a live session
  adopts an equal reset, so a cancelled resume stays cancelled through that generation's exit-only
  repeat. Finally, the parked prompt is stored with the thread row: a daemon restart restores the
  dispatch and its schedule delivers the person's message instead of the policy's "continue".
- **One provider limit arms one schedule.** The bridge can report one pause twice: the prompt's
  typed limit before the completion and the same reset on the exit report after it. The
  closed-completion wait now collects those limits and applies one after the wait, preferring the
  exit report's reset, and does not replace a schedule the turn already armed for that reset. The
  attempt counter keeps its first value and the jitter is no longer silently changed.
- **A paused resume is only fired, held and released by the record that owns it.** A fire now checks
  that the thread's record names the schedule before it claims the attempt in the ledger, and the
  daemon resyncs that record before it starts the ticker, so a restarted daemon cannot consume a due
  attempt it never knew about. A delayed report from an older session
  generation no longer overwrites a newer turn's applied-reset marker (the marker is only written by
  the generation that owns the turn), so that turn's own completion cannot re-arm a pause the person
  cancelled. The failed-write retry decides whether a pause holds it with the same
  `pause_parks_turn` predicate `advance_queue` uses: a pause armed by another generation does not
  hold a dispatch it does not name. A newer limit that replaces a parked pause keeps carrying the
  prompt the pause was holding, so a pump-end advance cannot deliver it into the paused provider.
  Finally, a parked prompt whose ledger schedule did not survive a restart is released exactly as a
  cancel releases it — recorded as `LimitResumeReleased` with the limit cleared — instead of running
  while the thread still claims to be rate limited.
- **Shutdown, restart and firing keep the parked prompt and its own turn.** A
  graceful daemon shutdown now leaves a prompt parked behind an armed schedule exactly as it is, so
  reopening restores the dispatch and the schedule delivers the person's message instead of the
  policy's "continue". The restart resync restores schedule ids from the ledger even when the limit
  history cannot be read, and the ticker retries a failed ledger read until it succeeds, so a
  restored pause never stays unnamed. A fire only releases the pending turn its own pause parks: a
  Send's startup that merely happens to be pending is left alone and spends no attempt. If a claimed
  fire then finds the record no longer names its schedule, it marks the attempt `Cancelled` with
  "superseded before delivery" instead of leaving it looking `Fired`, and a newer row that replaced
  the attempt is untouched. A release whose journal append fails is no longer hidden by a cached
  summary: the next tick publishes the running state.
- **A request refused after an agent death names what actually closed.** The client keeps the close
  it observed (stdout EOF, a failed read, a writer failure or the process exit) and uses it when a
  later request is rejected, so a stdout death no longer looks like a dead writer in the failure row.
- **A second Stop retries a cancel the harness did not take.** Stop used to record the intent
  before sending the cancel and then treat every later Stop on that turn as already stopped. If the
  first cancel failed while the session stayed open (a transient interrupt error), the turn kept
  running while the UI showed it stopped. Every Stop on a still-claimed turn now tries the cancel
  again; only a cancel that had nowhere to go counts as done.
- **A failed write and a Stop can no longer leave a turn Working.** Whether a prompt whose session
  went away goes back to the queue or the turn ends interrupted is now one decision under the
  turn's dispatch lock. A Stop that landed between the old check and the requeue made the requeue
  fail quietly, and the turn stayed Working with nobody delivering it.
- **A closed transport's exit report always beats the wait's deadline.** The completion wait after
  a dead transport now polls its stream before the deadline, matching the idle fallback, so an exit
  report that is ready at the same moment is the row the turn keeps instead of the generic close
  notice.
- **A proxy restart no longer drops a session a new message just claimed.** A restart that
  inspected a thread as idle now re-checks under the same lock as its detach that no turn became
  active in between. A Send that claimed the session keeps it, and the new proxy routing applies on
  the thread's next session start instead of shutting down an agent that is already writing.
- **A Stop the person saw acknowledged never replays.** Stop is recorded on a turn even when its
  prompt is already on the wire. If the session detaches before the cancel reaches it (a restart, a
  shutdown, a model change), the write's later failure ends the turn as interrupted instead of
  writing the stopped prompt again on a fresh session.
- **An approval buffered behind a closed completion expires with the turn.** The turn's settlement
  detaches the transport, so no session could receive an answer; the request was never published,
  so it is dropped instead of becoming a cue nothing can resolve. Tool and text updates buffered in
  the same window still reach the turn.
- **A limit notification without a reset no longer ends the wait for the exit report.** Only the
  process-exit report is terminal for a completion on a closed transport, and that report now
  carries the provider reset itself. An ordinary limit that arrives first no longer detaches the
  session and promotes queued work before the exit's reset has armed auto-resume.
- **A duplicate exit reset no longer undoes a cancelled auto-resume.** The reset a turn already
  applied is remembered on the turn itself, not only in the live schedule, so the exit report's
  repeat of that same reset cannot arm a new schedule after the person cancelled the resume while
  the report was still arriving. A different, newer reset still arms.
- **A Stop followed by the session's death ends interrupted, not with an error row.** The death the
  transport reports behind the Stop is incidental to the cancel, so its held report is dropped
  instead of taking the stopped turn's one row; a limit it carried was already applied on its own.
- **A closed stdout is reported as an EOF, not a write failure.** The ACP client carries the part
  of the transport it observed closing on `Closed`, and the Antigravity prompt path uses it, so a
  stdout death no longer looks like a dead writer in the turn's row. The generic stdout-close
  notice carries the same kind, so a failed read is not reported as an EOF either.
- **A prompt whose session was detached mid-write is delivered again.** When a write fails after a
  restart, a shutdown or a model change detached its session, the turn is still active and no other
  path owns it. The prompt now goes back to the queue and is written on a live session or a fresh
  startup instead of leaving the turn Working with nobody delivering it.
- **An ACP request registered while the reader drains can no longer be lost.** The closed check and
  the pending-map insert happen under one lock, so teardown either drains the request or rejects its
  registration with `Closed`; a request inserted after the final drain no longer waits for a reply
  no reader can deliver.
- **An idle agent that only the process exit announces is detached immediately.** An exit whose
  stderr carries a rate limit used to publish only the limit, so the pump never learned the session
  was dead: the dead agent stayed attached and the next message failed on it. The exit report now
  always follows its limit, so the session is detached and the next message starts a fresh agent.
- **A stdout read error is no longer mistaken for the process-exit report.** Transport deaths now
  carry their kind (EOF, read, write or exit). Only the exit kind ends the wait for a closed
  transport's final report, so a read error that precedes the exit cannot detach the session and
  promote queued work before the exit's rate-limit reset has armed auto-resume.
- **Tool updates buffered behind a closed transport's completion reach their turn.** Events that
  arrive inside the exit-report window are applied to the completing turn before it settles, so a
  tool card that completed there no longer stays Running. The idle fallback also prefers a queued
  report over its deadline, so the exit report names the row whenever both are ready.
- **The ACP fixture models a death only the exit can report.** `agy-fixture` can answer a turn and
  then exit while a keeper process holds stdout open, so the reader never sees EOF; the reset it
  prints on stderr makes the exit report a typed limit, which is the ordering that used to leave
  the dead session attached.
- **Characters split across streamed chunks arrive intact.** OpenCode's event stream and the MCP
  hub's SSE client now carry an incomplete trailing UTF-8 sequence into the next chunk instead of
  decoding each chunk alone, so an emoji or CJK character split between two chunks is no longer
  replaced by `�`. A chunk of invalid bytes is skipped with one replacement character per bad
  sequence instead of quadratic copying. A character cut off by the end of the stream is dropped
  with the unterminated last line or event it was part of, which neither reader ever dispatches.
- **An ACP cancel can no longer overtake the prompt it cancels.** `send` reports the turn as
  running only after `session/prompt` has been flushed to the agent, so an immediate interrupt
  sends `session/cancel` after the prompt. Waiting for the writer queue and for the flush share one
  ten-second deadline; when it expires the writer is stopped and the agent killed, so a blocked
  frame can never reach it later. A timed-out write ends the turn with a single failure and detaches
  the dead session, so the next message starts a fresh one. A Stop that arrives before the prompt is
  dispatched, including while the session is still starting, ends the turn as interrupted without
  writing anything.
- **A Stop belongs to one turn, and a thread starts one agent at a time.** Each turn now carries its
  own dispatch state, so Stop decides atomically whether the prompt can still be dropped or needs a
  cancel: a Stop during startup drops that prompt even when a follow-up is already queued, and the
  follow-up is then delivered on the same newly started session instead of starting a second agent.
  A Stop that arrives for a turn that already ended no longer cancels the turn that replaced it, and
  a Stop with a full writer queue waits at most ten seconds for it before the writer is stopped and
  the agent killed, instead of waiting for the queue to drain.
- **Every ended turn advances the queue, exactly once.** A completed turn, a stopped one, a failed
  prompt write, a failed startup and a dead session all end through one settlement: it checks the
  turn is still the active one, publishes exactly one `TurnCompleted` (and at most one error row, so
  a Stop racing a failure or a bridge error racing a write failure cannot double-report), and
  promotes the next queued message under the same lock, so a Send that arrives during the failure
  queues behind that message instead of jumping ahead of it. A failed startup now reports a failed
  turn instead of leaving the thread Working. Each session startup carries a generation: one that
  returns after a restart or a shutdown shuts its session down instead of attaching it, and a
  detach only clears the generation it inspected, so a late path never drops a session it never
  saw. A delivery whose session was detached starts a fresh one instead of leaving its turn
  Working. A transport that died mid-turn (a writer I/O error, a cancel that timed out, an agent
  that exited) is detached before the next turn is promoted, so it starts a fresh agent rather than
  being written to a closed client, and a Stop that races that death is treated as delivered. A
  writer I/O error also marks the ACP client closed, and an agent the client killed itself after a
  write deadline or a shutdown no longer adds a second exit-error row. Replies the ACP reader sends
  while answering the agent queue under the same deadline as every other frame, so a full writer
  queue cannot park the reader.
- **A failed startup no longer strands the turn waiting behind it.** When a startup fails after its
  turn was stopped (or after the thread moved on), the message queued behind that turn, or sent
  after the stop, is still promoted and delivered on a fresh agent instead of staying Working with
  no session. A startup that has no turn to carry (a Stop settled it before the startup reached the
  thread) starts no session at all and leaves the next message its own startup; a startup failure
  only ever ends the turn it captured, never one that arrived afterwards.
- **A session's event pump speaks only for its own session.** Every pump carries the generation of
  the session it serves and drops its events once the thread has detached that session; every
  detach stops the pump. A late `TurnCompleted` from a dead transport can therefore no longer fail
  the turn that replaced it, and a stream that ends while a promoted turn's prompt was never
  written leaves that turn for a fresh session instead of failing it. The pump reads the session's
  transport health from a lock-free flag rather than the session lock, so a write that is still in
  flight (waiting for its own reply) never stops the pump from draining the events that unblock it.
- **A transport failure is tagged where it happens, so only it shares a row.** The ACP writer-error
  path, a closed or exited agent, and a prompt that failed because the transport died report a
  distinct transport-death event; the daemon collapses exactly those reports and the failed-write
  row for the same turn into one failure, which keeps the agent's stderr text. Any other harness
  diagnostic is always its own row, so one buffered before a death can no longer take the failure's
  place and hide it.
- **A writer I/O error closes the ACP client and kills the agent before waking a caller.** An agent
  that closed its stdin but stayed alive can no longer survive under a client the daemon still
  believes is open, so the prompt that observes the error always finds a closed, dead transport.
  The error also keeps the writer's own I/O detail ("Broken pipe"), and the daemon's one failure row
  for that write includes the agent's stderr tail too, so a diagnostic printed just before stdin
  closed is not lost.
- **Detaching a dead session and failing its turn are one step.** The pump no longer clears the
  session slot and then re-locks to settle the turn it left behind: both happen under one record
  lock, so a delivery cannot see the empty slot in between and start a replacement agent for a turn
  that is about to be marked failed. When the pump instead leaves a still-pending turn for a fresh
  startup, the dead session's held transport report is dropped with it, so the retry does not
  inherit the old session's death as an error row on an otherwise successful turn. A failed
  startup clears its own slot and settles the turn it carried under that same lock, so a second
  startup scheduled for the same turn (a Send, a delayed queue advance) can no longer take the
  empty slot, start an agent and write the prompt just before the turn is recorded as failed.
- **A dead agent's exit report still reaches the turn's one row.** When stdout closes before the
  process is reaped, the prompt that wakes on the EOF now waits briefly (up to 500 ms) for the
  supervisor's exit report and the stderr drain, and merges the exit status and the agent's last
  stderr line into the same failure row. A rate-limit reset that only the exit report carries still
  reaches the limit and auto-resume handling, and the writer that sees stdin close waits for the
  stderr reader to drain the pipe before it wakes a caller, so a diagnostic printed in the same step
  as the close is not lost.
- **An agent that closes between turns gets one failure row, not two.** The adapter reports that
  death twice (the generic stdout close, then the exit status with the stderr it drained). The
  reports are now merged per session generation and published as one row from the exit report
  itself, so the generic notice can no longer take the row and hide the exit status and stderr.
  The row never waits for the session's stream to end: a live adapter keeps its event sender alive
  for as long as the daemon holds the session, so that stream may not end at all. A generic close
  with no exit report behind it publishes after a bounded 500 ms wait, and the dead session is
  detached with the row, so the next message starts a fresh agent.
- **A rate limit that arrives after `end_turn` still pauses the thread.** ACP can answer a turn and
  only then exit, leaving the provider's reset on the exit report rather than on the turn. The
  completion now sees the closed transport and waits (up to 500 ms) for that report before it
  detaches the session and promotes the queue, so the schedule is armed and the message queued
  behind the turn waits instead of starting at once on a fresh agent. A death between turns still
  publishes its one diagnostic row, but without flipping a thread whose auto-resume just armed from
  Scheduled to Error, and a stderr-less exit report now names that row instead of the longer
  generic stdout-close notice (reports of one kind are still compared by detail).
- **The ACP test peer models a limit that only the exit report carries.** `agy-fixture` can answer
  a turn, close stdout and exit with the reset on stderr, both right after `end_turn` and as an
  idle death, and it can exit mid-turn with no stderr at all, so all three orderings are covered
  end-to-end.
- **A pump ends with the session it detached.** When a turn settles on a closed transport, or an
  idle death is published, the pump now detaches and shuts its session down, schedules any
  successor and returns instead of waiting for a stream end that the session it still holds keeps
  from happening. Every other detach (a Stop, a restart, a model change, a failed prompt write, a
  shutdown) already aborts the session's pump, so one path ends each pump.
- **The ACP test peer models a death between turns and a stalled reader.** `agy-fixture` can now
  answer a turn and then exit, so an idle death can be tested end-to-end without another Send, and
  it can answer, print a rate-limit reset on stderr and stop reading stdin, so a prompt larger than
  the pipe buffer exercises the write deadline, the typed limit, the persisted schedule and the
  held queue through the real adapter.
- **A prompt that never reached the agent still reports its rate limit, but only when the adapter
  says so.** When the agent closed stdin before the next prompt could be flushed, the failure row
  still carries the agent's stderr and exit detail, and a reset time printed there reaches the
  usage-limit path. A write that times out because the agent stopped reading stdin collects the same
  stderr tail and exit detail, so a reset time printed before the stall still arms the schedule and
  the queued message waits instead of running into the limit. The ACP adapter parses that detail
  itself and returns a typed limit signal, and the daemon arms the resume only for that signal, so
  another harness's transport error that merely says "payload size limit exceeded" stays an
  ordinary failed turn. A typed limit reads as `Rate limited: <message>` instead of a rejected
  write. The limit is recorded and its schedule armed only while the failed write still owns the
  turn and its session: a shutdown that interrupted the turn while the write was pending drops the
  late limit instead of leaving a schedule that would fire after restart.
- **A model change during a startup discards that startup.** Failing over while a session is still
  booting the limited model supersedes the startup, so the resume runs on a session started with
  the new model instead of the one that was already on its way.
- **A missing `stopReason` is not a completed turn.** A prompt result without a string stop reason
  now ends the turn as a failure ("the agent ended the turn without a stop reason") instead of
  being treated as a normal `end_turn`.
- **A turn stopped by `max_tokens` or `max_turn_requests` is no longer shown as completed.** The turn footer says "Stopped: the agent hit its token limit" (or its turn-request limit) even when
  the agent produced no output, and its Reply button puts the cursor back in the composer instead of
  resending the prompt (a message sent during the turn is already queued, so a resend would run it
  twice), as does a failed or interrupted turn, whose button no longer says "Retry" while only
  focusing the composer; `end_turn` remains the only normal completion.
- **A Stop after Antigravity's turn ended no longer interrupts the next turn.** The interrupt flag
  is cleared when a prompt is sent and only set while a prompt is running, so a late Stop cannot
  colour the following turn.
- **An agent that exits at startup no longer replaces itself forever.** A turn whose own startup's
  session loses its event stream before the prompt is claimed now ends as failed ("the agent exited
  before it accepted the prompt", with the agent's stderr when there is any) and the queue advances.
  A promoted message may still move off the previous turn's agent once, but a session started for a
  turn is that turn's only attempt, so a harness whose sessions all die at start fails the turns it
  was given instead of starting replacements in a loop.
- **A transport death's one row keeps the agent's stderr.** The bridge usually reports a dead
  transport first with its generic stdout-close notice and only then with the prompt failure that
  carries the agent's stderr. The first report is now held for the turn's settlement, later reports
  sharpen it, and the settlement publishes the most specific detail as the single row, so the
  generic notice can no longer take that row and leave the stderr out.
- **A refused or dropped ACP frame tears the client down.** When the ACP writer task exits without
  writing or acknowledging a queued frame, the client is now closed and the agent killed before the
  caller sees the error, so a later send can never find an open client behind a dead writer.
- **A titleless `tool_call_update` keeps the tool's name, summary and input.** Updates are merged
  into the call's last title, kind, input and locations, so a later title reaches the row while a
  status-only update can neither rename a kind-only call to "other" nor empty the expanded card's
  input.
- **Antigravity inlines UTF-16 text attachments with a BOM.** The shared attachment reader decodes
  UTF-8, UTF-16LE and UTF-16BE byte-order marks, so the text is embedded instead of falling back to
  a link. UTF-32 files and text containing NUL bytes stay links, and so do all text attachments on
  Claude Code, Codex and OpenCode, which pass a path reference.
- **The ACP test peer is no longer a daemon binary.** `agy-fixture` lives in its own `publish =
  false` workspace crate that the Antigravity test builds on demand and locates from Cargo's JSON
  output, so `cargo run -p h4rn-daemon` is unambiguous again and `cargo build`/`install` ship only
  `h4rnd`.

## 1.0.1 — 2026-11-19

A patch release for the clients and the relay: the post-1.0 UI fixes, project folders in the
sidebar, skill adoption, and the new relay defaults. The daemon protocol and the transport are
unchanged apart from additive project requests and the skill candidate's `managed` field.

### Fixed

- **Appearance settings take effect and persist.** The color scheme now applies at start and on
  change, and the terminal's "match app" choice is stored (`h4rn.terminalMatchesApp`) and applied
  to the terminal palette; turning it off pins the terminal to its dark palette.
- **Dialogs and the command palette stay inside the window and centred.** The entrance animation
  no longer stacks a second `-50%` offset on the placement translate, which threw dialogs up and
  left while they opened; tall dialogs now scroll instead of overflowing short windows.
- **Settings rows line up.** Controls sit at the trailing edge, and a lone switch stays on the
  label row on phones.
- **Every shortcut is a `⌘`/`Ctrl` chord from one rebindable registry.** The single-key and
  `G`-sequence shortcuts are gone, so typing never runs a command; a command that does not apply
  now leaves the key alone, and a new binding must include `⌘`/`Ctrl` and may not collide with
  another command. `⌘/` (Ctrl+/) opens the shortcut sheet.
- **The sidebar footer no longer duplicates Settings.** The MCP & skills button is gone, and so is
  the hardcoded PR badge.
- **Attachment chips are cards** that show the file type and size, and the start-a-thread box is
  wider.
- **The model picker follows the selected harness,** hides harnesses that are not detected and
  shows the thinking modes each harness supports.
- **The Coolify compose file does not trust forwarded-for by default.**

### Added

- **Projects in the sidebar.** A project is a folder on a host that the sidebar lists before it
  has a thread. Add one by opening an existing folder, creating a new folder (optionally running
  `git init`) or cloning a repository; projects sort and reorder, and New thread can start in a
  project's folder. The protocol gains `Project`, `ProjectSource` and directory listing frames.
- **Skills already installed in harness folders are detected and can be adopted.** The scan
  reports whether a copy is h4rn-managed, and a matching folder can be taken over without
  touching its files (h4rn writes its marker) or synced through the registry.
- **Settings → Hosts and Devices are one page.**

### Changed

- **The default relay is `h4rn.spwnd.dev`.**

## 1.0.0 — 2026-11-15

The first stable release. h4rn is a single Rust daemon (`h4rnd`) behind one typed WebSocket
protocol, with the desktop, mobile and browser clients as pure views over it. v1 ships:

- **Daemon and protocol:** a typed protocol with generated TypeScript bindings, an
  event-sourced thread lifecycle (SQLite), and Claude Code, Codex, OpenCode and Antigravity
  harnesses with approvals, terminals, blobs and metering.
- **Transport and pairing:** the Noise `IK` / `IKpsk2` secure transport (native and wasm), direct
  and relay paths with resume, scoped pairing with a typed short code, and the PSK-possession fix
  (a wrong one-time secret no longer admits a device). The pre-attach handshake is bounded
  (`handshake_timeout` 10 s, `restart_timeout` 5 s, enforced inside `SecureService::accept`), the
  `Open` record is validated before authorisation, and every failed `Open` gets the same
  `NotPaired` reject.
  A legitimate pairing no longer fails when the daemon's durable pairing write is slow: the
  client waits up to `establish_timeout_ms` (10 s, the daemon's own handshake deadline) for the
  first reply on a fresh channel, and only an established path uses the 1 s liveness limit.
- **Connect and sharing:** the OrbitID-backed relay and registry, MCP sharing and the tunnel,
  content-addressed skills, subagents as child threads with daemon-enforced delegation policy, and
  forge integrations.
- **Clients and updates:** the quiet native UI, the desktop updater notice, Settings → About,
  and Settings → Harnesses with CLI versions and updates (ADR-043).
- **Packaging:** installers, daemon archives, winget/Homebrew/AUR templates, the Helm chart and
  the Docker image.

### Known limitations

- macOS and iOS builds and flows are unverified: they were not exercised on the Linux
  development host.
- The Android UI was built but not driven end to end on a device or emulator.
- A new thread cannot request a worktree (`CreateThread` with `worktree` returns
  `NotImplemented`); per-thread worktrees are not implemented. Subagent worktree isolation is.
- Remote-host subagents are not implemented: a subagent runs only on its parent's host.
- Gitea and Forgejo have no workflow re-run API, so re-run is unavailable for them.
- The desktop updater needs a signing key: the repository carries a development placeholder, and
  release builds must supply the real updater key and `latest.json` endpoint.
- The OrbitID-backed suite was not run for the final release commit, and the Docker-based suites
  (relay, connect, remote, forges) were skipped on the release host.

## Development history (pre-1.0)

### Council round 6: a wrong PSK no longer pairs a device (P0, N1–N4)

- **A wrong one-time secret no longer admits a device or burns the real one (P0).** `IKpsk2`
  mixes the PSK only into the responder's message 2, so the daemon could not verify possession at
  message 1, yet it consumed the secret, allowlisted the key and ran the pairing hook there. Anyone
  who knew the daemon's public key could pair with a random secret during a `pair --direct`
  window, lock the real phone out and later connect over plain `IK`. A PSK-authorised new device is
  now provisional: possession is proven by the first transport record decrypting under the
  PSK-derived keys, and only then is the secret consumed, the device recorded and allowed, before
  any `Welcome` or ticket. A record that does not decrypt is refused as `NotPaired` and nothing is
  touched.
- **A paired client is no longer wedged by a stale secret (N1).** A device admitted just before
  its socket dropped kept retrying `IKpsk2` with a consumed secret and got no reject. The
  initiator (native and wasm) now always opens with plain `IK` and restarts once with `IKpsk2`
  only after a `NotPaired` reject.
- **Revocation is read afresh during the handshake (N2).** The policy was cloned once before
  message 1; it is now re-read after the handshake, so a mid-handshake `revoke()` refuses the
  session.
- **The unpaired-device refusal test is exact (N3).** It now requires `device is not paired`.
- **Docs (N4).** `docs/transport.md`, ADR-042 and the round-5 entry describe possession being
  proven by the first transport record and the plain-first fallback; the round-4 K2 backoff
  wording is corrected.
- **An unknown key can no longer hold a daemon task open (Q1).** After a `NotPaired` reject the
  server waited for the restart with no deadline, and `/secure` needs no credentials. `accept` now
  bounds the whole pre-attach phase (`handshake_timeout`, 10 s) and the restart wait
  (`restart_timeout`, 5 s), so every caller (`/secure`, the relay connector, `/secure-mcp`) is
  covered.
- **A PSK with a bogus resume token no longer pairs (Q2).** The `Open` record is decoded before
  authorisation, and a PSK-authorised device that also sends a token is refused with `NotPaired`
  before it is allowlisted or the secret is consumed.
- **A failed `Open` rejects alike for every key (Q3).** The `NotPaired` reject no longer depends
  on whether a secret is armed, so it cannot tell an allowed key from an unknown one.
- **Paired devices leave the secret armed, now pinned (Q4).** Documented and tested.
- **Test gaps closed (Q5).** The native `retry_with_psk` path and the daemon's forged-first-record
  branch over a real WebSocket are covered.

### Desktop app updates and harness CLI updates (v1)

- **The desktop app tells you when a newer h4rn exists.** The Tauri shell checks the configured
  updater endpoint (`latest.json` on GitHub Releases) 20 seconds after launch and every 6 hours.
  A missing endpoint, the development placeholder key or no network is logged and otherwise silent.
  A newer release shows a quiet notice, "h4rn X.Y.Z is available", with **Restart to update** and
  **Later**; Later hides it until the next check. Download progress is shown, and the install
  relaunches the app. Web and mobile never show it (mobile updates arrive through the stores).
- **Settings → General → About** shows the app version, **Check for updates**, the last-checked
  time and an automatic-check toggle. The shell exposes `app_update_status`, `app_update_check`,
  `app_update_set_auto` and `app_update_install`, plus the `h4rn://update-checked` and
  `h4rn://update-progress` events.
- **Settings → Harnesses** lists Claude Code, Codex, OpenCode and Antigravity with the installed
  version, the latest npm version and an **Update** button that streams the command's output. The
  Settings nav shows how many harnesses have updates. `ListHarnessVersions` (view scope) and
  `UpdateHarness` (admin scope) are new requests; output arrives as `HarnessEvent` frames. The
  update runs without a shell, arguments as an array, and is refused while that harness has an
  active turn. Homebrew or system-package installs show the command to run instead; Antigravity
  has no registry source and reports "unknown". See ADR-043.

### Council round 5: per-device handshake patterns, self-driving peer retries and honest tunnel capabilities (M1–M3)

- **An armed one-time PSK no longer locks out paired devices (M1).** The daemon passed the live
  secret into every responder, so an allowlisted device that correctly initiated plain `IK` failed
  with `Handshake("decrypt error")` for the whole `h4rnd pair --direct` window (and permanently
  with `H4RN_PAIRING_PSK`). The pattern is now chosen per device: while a secret is armed the
  daemon reads message 1 with a no-PSK responder first and replays it through an `IKpsk2`
  responder only when that cannot use it. A paired device connects and leaves the secret armed; a
  new device pairs and consumes it; a device without the secret is refused. A client holding a
  resume ticket never sends the PSK. (Round 6 corrected where possession is proven: see below.)
- **Peer admission retries on its own timer (M2).** A failed `register_host` used to wait for the
  next topology report, which may never arrive while the peer set is stable. The directory keeps
  the last merged set and a background driver re-applies it on the bounded backoff deadline; the
  timer is only armed while a retry is pending. A peer is admitted after storage recovers without
  a second `replace_source`.
- **The tunnel no longer advertises `resources/subscribe` (M3).** The tunnel has no subscribe
  method (`METHOD_NOT_FOUND`), yet its `initialize` omitted `subscribe: false` that the local
  server already sends. It now advertises `resources.subscribe: false`, and the docs no longer
  claim that operation is guarded.

### Council round 4: MCP tunnel authorization, peer admission, direct pairing and upload ownership (K1–K4)

- **Every protected MCP tunnel operation revalidates its grant (K1).** Resources and prompts used
  the scope fixed when the tunnel opened, so a device excluded by `allowed_devices` or a server
  the owner had unshared was still readable through an open tunnel. One guard now re-checks the
  authenticated peer, the current share and the device restrictions before `tools/list`,
  `tools/call`, `resources/list`/`read` and `prompts/list`/`get`; tool policy and
  approvals stay in the shared call path. Covered by a persistent-tunnel test that unshares,
  narrows the policy and excludes the device.
- **A failed peer admission is retried instead of leaving the peer unadmitted (K2).** The
  directory skipped any peer already in its in-memory set, so a `register_host` write failure
  stuck for the rest of the run. It now decides from the registry: a peer is skipped only when a
  `host` entry exists for its key and the transport already allows it; otherwise it retries with
  an immediate first retry, then exponential backoff (500 ms before the third attempt, doubling, capped at 30 s). A
  `client` key is still never re-roled.
- **A phantom direct pairing is refused, and an undeletable QR cannot be re-armed (K3).** The
  transport pairing hook is fallible: if the new device's registry entry cannot be written, the
  handshake gets `NotPaired` and the device is not added to the allowlist. If invalidating the
  consumed `direct-pairing.json` fails, the daemon records the BLAKE3 hash of the PSK in
  `direct-pairing.consumed` and the watcher refuses to arm that file after a restart (best
  effort, no secret stored).
- **An in-flight upload belongs to the device that opened it (K4).** `UploadSession` records an
  owner — the authenticated Noise key for a remote session, `Local` for loopback — and
  `begin_upload`, `append_chunk`, `commit_upload`, `abort_upload` and `query_upload` return
  `UploadNotFound` to anyone else. Binding by device, not connection, keeps resume-after-reconnect
  working while another paired device can no longer append to, query, commit or abort the stream.

### Council round 3: pairing, registry, approvals, resume claims and deleted-file diffs (H1–H4, I1–I4)

- **QR pairing now completes the SAS comparison and waits for the host (H1).** The phone derives
  the string in Rust from its own key and the daemon key pinned by the QR, shows the comparison
  screen, and pins nothing until "They match". It then waits in a pending state until the host
  approves the device; a timeout explains what to do and never reports success early. Both QR and
  typed-code flows are covered in vitest and the remote e2e now pairs the QR path through host
  confirmation as well.
- **A restart no longer re-admits devices revoked while connect was unreachable (H2).**
  Connect-provenance clients and peer hosts load unverified: off the transport allowlist and
  without effective scopes until the first connect snapshot or peer report of this run. Direct
  pairings stay admitted. Trade-off documented in ADR-042 and `docs/transport.md`: a
  connect-paired phone cannot use a direct or tailnet path until the daemon has reached connect
  once.
- **A failed direct-pairing invalidation hook refuses the pairing (H3).** `consume_psk` takes a
  fallible hook; if the one-time file cannot be deleted, the handshake gets `not paired` and the
  PSK stays consumed, so the QR cannot be re-armed after a restart.
- **Registry write failures are reported instead of swallowed (H4).** `persist` returns an error:
  confirmations that cannot be written roll back and surface through `ConfirmPairing`, while
  revocations stay revoked in memory and are recorded in a `devices.revoked` sidecar that the next
  start applies and clears. Peer-host updates log and skip admission rather than pretending.
- **An approval cannot outlive its grant (I1).** `confirm_tools` / `confirm_all` approvals were
  raised from a grant snapshot read before the wait, so unsharing the server, narrowing its policy
  or removing it during the wait still ran the call after the owner approved. Grant changes now
  withdraw the matching cards (`mcp_share_approval_resolved` with `cancel`), and the daemon
  re-reads the grant and re-checks the authenticated peer after the answer and again immediately
  before dispatch. A changed grant fails the call with `GrantChanged`.
- **A dropped caller withdraws its approvals (I2).** The owner's `/secure-mcp` loop awaited each
  call, so a pending approval blocked every later call on the tunnel and a card outlived the
  caller. It now keeps reading frames, runs at most eight calls at once, and — when the transport
  reports that the session has no live path left — withdraws that `server → machine` grant's cards
  and drops the in-flight calls.
- **A cancelled auto-resume cannot fire (I3).** `fire_schedule` re-checked only `closed`/`active`
  after the proxy and session I/O, and `finish_schedule` then overwrote a `Cancelled` row with
  `Fired`. Firing now claims the exact attempt (`schedule_id` + `attempt`, `Scheduled`/`Waiting`
  → `Fired`) under the thread lock that `cancel_resume` also takes; cancellation and the claim are
  conditional ledger updates, so exactly one wins. `finish_schedule` refuses a cancelled or
  superseded row, and a cancelled resume starts no turn and does not switch models.
- **A deleted file diffs again (I4).** `diff` resolved the target with `Existing`, so a file the
  IDE was asked to show after deletion failed with `NotFound`. It now resolves with
  `ResolveMode::Create`: the nearest existing ancestor is canonicalised, dangling symlinks and
  escapes are refused, and a missing target is `after: None` for both `HEAD` and agent-turn diffs.

### Council round 2: pairing, direct pairing and registry lifecycle

- **`h4rnd pair --direct` can pair again (E1).** A live one-time secret now opens PSK pairing;
  clearing or consuming it closes the window. The watcher no longer needs a test-only `with_psk`.
- **A used direct QR cannot be replayed after a restart (E2).** The consumed hook deletes the
  matching `direct-pairing.json` before the device is authorised.
- **Direct-pairing files have one owner (E3).** Expired files are deleted, the watcher clears only
  the secret it installed, an operator `H4RN_PAIRING_PSK` is never replaced or cleared, and the
  armed scopes are dropped with the secret.
- **Relay-provisioned devices are pending until the host confirms (E4).** `DevicePaired` and
  snapshots register the key with no effective scopes and off the transport allowlist; Settings →
  Devices shows the SAS with Confirm/Reject, backed by `ConfirmPairing` (`admin`). Snapshots never
  promote a pending key. QR pairings follow the same rule.
- **Revoked peer daemons do not survive a restart (E5).** The first authoritative peer report
  reconciles persisted connect-provenance host entries, removing and revoking keys that are gone.
- **A client pairing never overwrites a peer daemon (E6).** `insert_scoped` keeps the existing
  `host` entry and logs a warning instead of re-roling it.
- **A direct pairing without `--scope` grants `view` and `approve` (E7).** Terminal, files and admin
  need an explicit `--scope`; the same default applies to old files and an unarmed operator PSK.
- **Terminal ownership uses the verified device (E8).** A remote client's `Hello` device id is a
  claim; terminal ownership and the remote audit trail use the registry id or the handshake key.

### Council round 2: MCP sharing over the relay, real approvals, device ids (F1–F3)

- **MCP tunnels can use the relay (F1).** Relay frames carry an explicit `service` (`secure` for
  clients, `secure_mcp` for peer daemons). A daemon multiplexes peer sessions over its existing
  relay socket, targeting another machine of the same account with a live daemon; user devices
  cannot open `secure_mcp`. Direct and tailnet paths still rank ahead of relay.
- **Confirmation policies raise a real approval (F2).** `confirm_all` / `confirm_tools` produce a
  pending card in the owner's UI with the tool name and a bounded argument preview. It needs the
  `approve` scope, expires closed after two minutes, is cancelled when the tunnel drops, and is
  re-read with `PendingApprovals` after a reconnect.
- **`allowed_devices` matches a real id (F3).** The peer daemon's connect device id is carried
  through discovery into `register_host`; the owner compares that recorded id, never a claim, and
  docs/mcp.md now states exactly what the list holds.

### Council round 2: files, mobile reachability, sync ordering and thread locks

- **Diffs require the `files` scope (G1).** `FsDiff` and `FsTurnChanges` were classified as
  `View`, so a view-only device could read file contents. `diff` and snapshot turn changes now
  also resolve through `resolve_inside(…, Existing)`, so a symlink pointing outside the workspace
  is refused instead of followed.
- **Release mobile builds reach the LAN and a tailnet again (G2).** Android's release network
  security config `base-config` and iOS ATS (`NSAllowsLocalNetworking`, `.local`, `ts.net`
  exception domains) now permit the cleartext candidates the daemon actually serves. Noise
  end-to-end encryption with the pinned daemon key is the security boundary, so ws:// adds no
  exposure; the rationale is in `docs/mobile.md` and `docs/transport.md`, and a unit test checks
  both native configs and the candidate-URL builder.
- **Skill-sync cursors are commit-ordered (G3).** `server_updated_at` is the transaction start
  time, so a slow push that committed after a fast one could be skipped forever. Each push now
  takes a per-user `BIGINT` sequence under a clock-row lock that is released at commit; the pull
  cursor is that sequence (opaque string on the wire). A legacy RFC 3339 cursor replays the full
  set instead of being misread.
- **A due auto-resume no longer freezes its thread (G4).** `fire_schedule` held the thread record
  lock across the proxy's failover HTTP calls and `session.shutdown()`, so `GetThread` and
  `SendMessage` on that thread waited tens of seconds. It now reads what it needs, releases the
  lock for the I/O, and re-checks `closed`/`active` before mutating.
- **Docs and UI stop implying two unimplemented paths (G5).** README no longer claims a Phase 1a
  scaffold, the stale protocol comments are corrected, ADR-022 records that only subagent
  worktrees ship, and the New-thread dialog, the inbox composer and the Delegate dialog disable
  other hosts with the reason that a new thread and a subagent both run on the daemon's host.

### Council round 1: authorization, transport and pairing

- **Binary PTY input is authorised (A1).** It needs `Hello`, the `terminal` scope and a viewer
  this connection attached; blob chunks need `Hello` and `approve`.
- **`/secure-mcp` authenticates the peer (A2).** The caller must be a registered peer daemon key;
  `machine` and device id come from the registry, not the frame; `allowed_devices: None` means the
  target machine's daemon only.
- **Authorization fails closed (A3).** A persisted device registry (`devices.json`) records scopes
  and pairing provenance per key. No entry means denied; the identity is the handshake key, never
  the relay's device id. Pairings made before scopes were recorded must be paired again.
- **Reconnect reconciles revocations (A4).** A relay snapshot removes connect-paired devices it no
  longer lists and ends their sessions; direct pairings are kept.
- **`h4rnd pair --direct --scope` is honoured (A5).** Without `--scope` a direct pairing grants every
  scope, now stated in the help. The pairing watcher also runs for daemons not signed in to connect.
- **Short authentication string for typed codes (A6).** The phone shows a 12-digit code derived in
  Rust and confirms it against the host's before pinning the daemon key. New request
  `PairingConfirmations`; wasm export `pairing_sas` (committed wasm rebuilt).
- **One QR pairs one device (A7).** The one-time PSK is consumed atomically at authorisation.
- **`SetThreadTab` and `Snooze` need `approve` (A8).**
- **Scopes are per machine in h4rn-connect (A9).** Admin on one machine no longer mints or revokes
  pairings for another.

### Cross-machine MCP sharing, target side

- **Shares now reach the target machine.** Each daemon keeps a peer directory (from connect, or
  added directly), dials a peer's `/secure-mcp` with its own daemon key, receives that peer's
  grants as pushed snapshots (share, unshare, policy change, server removal, peer revoked), builds
  the tunnel itself and registers the server with its hub. Unshare, revocation and a dropped
  session unregister it. B's MCP list shows the server as running on the owner.
- At that point the tunnel needed a LAN or tailnet path; council round 2 added the relay fallback.

### Council round 1: correctness and hygiene

- **IDE filesystem.** Creating or writing through a dangling symlink is refused instead of
  following it outside the workspace. Saving a file that was deleted mid-edit now returns a
  conflict with `current_etag: null` (the IDE conflict dialog offers "Recreate with mine" or
  "Leave deleted") instead of silently recreating it.
- **Journal.** `Journal::append` writes the thread row, the domain log and the wire log in one
  SQLite transaction.
- **Auto-resume.** A due schedule on an active thread waits silently instead of emitting an
  Error every second, and a message appended to an active turn cancels the stale schedule so it
  cannot fire a duplicate prompt.
- **h4rn-connect.** The skill-sync pull cursor is derived from the rows the pull returned, so a
  concurrent push cannot be skipped. The OIDC token exchange repeats `redirect_uri`.
- **Browser wasm freshness.** `scripts/wasm.sh check` rebuilds `h4rn-transport-wasm` with the
  pinned `wasm-bindgen` CLI and a path-remapped build and fails on any difference from
  `apps/ui/src/gen/transport-wasm`; CI runs it (a new `wasm` job). The committed wasm was
  rebuilt so it no longer embeds machine paths.
- **Lint.** `bun run lint` runs `biome check --error-on-warnings`, so any warning fails instead
  of scrolling past; the stale registry comment in `h4rn-harness` is fixed.

### Council round 1 (part D)

- **Usage numbers come from Rust.** `Usage` gains `generation_ms` and `tps` (tokens per second of
  generation, tool time excluded), computed by the meter; `ThreadSummary` gains
  `context_fill_percent`. The UI formats them and no longer divides output by wall time. Threads
  recorded before this change show `—` until their next turn.
- **Removed** the never-implemented `ProxyProbe` and `ProxyConfigure` requests.
- **Mock daemon is dev-only.** `?mock=1` works under `bun run dev` and in tests; a production
  build excludes the ~5.6k lines of mock code unless built with `VITE_H4RN_MOCK=1`.
- **CI** runs the Postgres-only `h4rn-connect` suites (`postgres`, `skills`) against a
  `postgres:16` service; `docs/release.md` lists the suites that still need OrbitID.
- **Tests.** `resume_now_acknowledges_before_a_slow_first_send` and its sibling no longer race a
  5 s event budget against a 5 s harness delay.

### UI fidelity round 4

- **Apply and restart (Providers).** `ApplyProxyOverrides` interrupts the live turn of every
  routed harness, drops its session, and the next message starts one with the new routing.
  Each per-harness override now reports its `config_path` and a redacted `preview` (secrets are
  `null`, never sent).
- **Fail over…** options carry an `account_label` (the credential name without directory or
  extension) and plain-text reasons; the card and the menu name the same account.
- **Test runs** show `48 passed` / `46 passed · 2 failed` in the tool row's result column
  (`ToolStats::Tests`, parsed in Rust from the shell output).
- The phone auto-resume card has its own padded layout; opening the right panel at a narrow
  width closes the sidebar to make room; every native `<select>` is a `ChipSelect` and a lint
  rule keeps it that way; the palette gained Deny, Changes, Subagents, IDE, Right panel,
  Terminal, Sidebar and Pair a device; `bun run lint` reports 0 warnings.

### Gaps left by UI fidelity round 3

- **Pairing scopes and a real short code (ADR-042).** The Devices checkboxes now choose what the
  paired device may do (`view`, `approve`, `terminal`, `files`, `admin`); connect records and
  signs them, and the daemon refuses anything outside them. The 8-character code is Crockford
  base32, single use, expires with the QR and is rate limited; the phone pairing screen accepts
  it (`POST /v1/pairings/claim-code`). `h4rnd pair --scope` sets scopes from the terminal.
- **Fail over…** on a limit-hit thread resumes now on another model or account: the daemon names
  its default and the eligible alternatives (`ListFailoverOptions`, `FailOver`).
- **PR detail:** a Commits tab, `required` marks on checks, View log and Re-run failed (GitHub
  check suites, GitLab pipelines; disabled with the reason on Gitea/Forgejo).
- **MCP import conflicts** use one "Resolve…" popover (keep mine, use theirs, rename, skip).
- **Tool rows** show `+N −M` on edits and match counts on searches, derived in Rust for all four
  adapters (`ToolCall.stats`).
- **Sidebar footer** names the host on a fresh install and counts real hosts otherwise.

### Credentials and remote sign-in

- **Browser storage never holds a credential.** The daemon token, pairing URI, Noise
  identity/pin/session and h4rn-connect access/refresh tokens now go through one platform secret
  store: Android Keystore / iOS Keychain behind `secret_*`, the OS keychain behind `keychain_*`
  on desktop, and AES-GCM envelopes in IndexedDB under a non-extractable `CryptoKey` on the web
  (ADR-041). Legacy `localStorage`/`sessionStorage` values are migrated on first boot and
  deleted; `?token=` and `?pair=` bootstrap secrets are consumed and stripped from the address
  bar, and `sessionStorage` keeps only short-lived, non-secret OIDC state.
- **OIDC sign-in completes on every shell.** The web returns through `/auth/callback` and
  reloads the route the person left, desktop waits on the loopback callback, and mobile opens the
  provider in the system browser and returns through `h4rn://callback`. The device-code grant
  remains as "Sign in on another device"; the remote e2e now drives both the browser redirect
  and the device-code fallback (from a fresh profile, since the relay refuses a revoked device's key) against Docker OrbitID.
- **Resume now acknowledges immediately.** `ResumeNow` finishes the schedule and returns before
  the harness produces its first token, and the resumed turn reports progress through
  `ScheduleChanged` and thread events, so a realistic slow harness no longer times out the
  request. A normal `SendMessage` likewise returns once the turn is recorded, and the thread
  record is no longer locked across the harness write, so a slow adapter cannot stall thread
  listings, snapshots or settings requests with it.

### UI: layout v2

- **One left sidebar, one right panel.** The nav rail and inbox column are merged into a single
  resizable sidebar grouped by project (folder + host), with Working / Done / Settled, Snoozed,
  search, and a hosts footer that opens presence, pairing and management. Settings, including
  MCP servers and Skills, temporarily replaces the thread list with its own nav and a back button.
  The sidebar collapses with ⌘B and keeps a needs-you dot on the reveal button.
- **Thread | IDE is one segmented toggle** (⌘E). The IDE follows the selected thread's project,
  keeps its tabs per project, and says "Restored N tabs" when it returns. Its file tree moved into
  the right panel's Files tab; the header carries a thread chip back to the conversation.
- **The right panel** is scoped to the selected thread: Changes (vs agent / vs HEAD, by turn),
  Files, and Subagents. It remembers open state, width and tab, opens with ⌘⌥B, and folds into one
  Changes | Subagents sheet on a phone, where Files and the IDE are desktop-only.
- **Pull requests** no longer claims a list column: the main area shows the list and the detail.
- **Shortcuts** add ⌘B, ⌘E, ⌘⌥B, D, ⌘J, ⌘P and T, and Esc now leaves Settings and MCP & skills.
- `apps/ui/scripts/screenshots.mjs` captures the new `panel-changes`, `ide-switch`,
  `sidebar-collapsed`, `p-changes` and `p-subagents` screens alongside the existing set, and the
  Playwright e2e drives the new view toggle and right panel against the real daemon.

### Phase 7 — packaging

- **Desktop bundles** ship on Windows (MSI and NSIS), macOS (universal DMG) and Linux
  (AppImage and `.deb`) with the `h4rnd` sidecar staged per target. Tauri's updater plugin is
  configured through a generated release overlay: `H4RN_UPDATER_ENDPOINT` selects the hosted or
  self-hosted manifest, `H4RN_UPDATER_PUBKEY` pins the minisign key, and signed `.sig`/`latest.json`
  artifacts are emitted only when the signing key is present.
- **Standalone `h4rnd` archives** for Linux x86_64 glibc/musl, Linux aarch64, macOS universal and
  Windows, each with a checksum, `README.txt` and contrib service files (systemd user unit,
  launchd plist, Windows scheduled-task scripts).
- **Android release signing** reads the upload keystore from
  `ANDROID_KEYSTORE_PATH`/password/alias/key variables (CI decodes `ANDROID_KEYSTORE_BASE64`) and
  falls back to debug signing locally; the Play internal track uploads through a fastlane lane.
- **iOS Keychain secret storage** implements `secret_get`/`secret_set`/`secret_delete` in Swift
  with `kSecClassGenericPassword` and `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`, matching
  the Android Keystore command surface; the CI macOS job compiles the Swift package for the
  simulator and uploads a signed TestFlight build when Apple credentials exist.
- **Relay image and chart**: `ghcr.io/<owner>/h4rn-connect` is built for `linux/amd64` and
  `linux/arm64` with Buildx on tags, compose is pinned to the published tag (with a local build
  override), and a Helm chart provides Deployment, Service, Ingress, PodDisruptionBudget and
  optional in-chart Postgres or an external database URL.
- **Tag-driven release workflow** (`.github/workflows/release.yml`) builds all targets into a
  draft release, writes `SHA256SUMS`, and generates review-only winget, Homebrew cask and AUR
  manifests. `docs/release.md` lists every secret and the release/update flow.

### UI: Quiet native redesign

- **Direction A ("Quiet native") replaces the Prompt Book look** across `apps/ui`: graphite
  neutrals with one 258° blue accent reserved for "you", Geist and Geist Mono self-hosted via
  `@fontsource-variable`, hairline panes, 4 px spacing, and the 4/6/8/12/14 radii scale.
- **Shell, inbox and thread** are rebuilt around the prototype: 212 px sidebar with hosts and
  connection line, 328 px inbox with Working / Done / Settled segments and state glyphs, a
  detail pane with provenance, an approval card above the composer, and a usage footer.
- **Subagents inspector, terminal, attachment tray/lightbox, command palette, new-thread and
  shortcuts dialogs, toasts** are restyled to the same grammar; the terminal follows the theme.
- **IDE** ports the prototype's file tree, agent-changes group, tabs, `Edit | vs HEAD | vs agent`
  control, change banner with Revert file / Accept, full-hunk diff bands and 26 px status bar.
- **Phone** gains the large-title inbox, 66 px rows, pushed thread header, compact approval card
  and review sheet, full-screen terminal with key bar, pairing consent flow, and a 14-day Usage
  chart.
- **Offline, loading, empty and partial-failure states** now use the prototype's copy and
  layout-shaped skeletons, including "Offline · threads as of HH:MM", "Showing 3 of 4 hosts",
  the paused-stream line and disabled approvals with a reason.
- **New mock-mode surfaces** for Pull requests, MCP & skills, Usage, Settings (hosts, devices,
  providers) and pairing are routed now and clearly marked as Phase 4–6 shells until their wire
  protocol lands.
- `apps/ui/scripts/screenshots.mjs` now captures the 22 prototype screens in light and dark at
  1440×900 or 390×844 into `apps/ui/screenshots/`, and `?scenario=` adds `loading`, `offline`
  and `error` states for review.

### Phase 4 — skills

- **Skill bundles** (`h4rn-skills`): directories with `SKILL.md` are
  canonicalised into a BLAKE3-addressed manifest (relative paths, sizes,
  digests, executable bits) and stored once under `skills/bundles/<version>`,
  with SQLite metadata in `skills/registry.db`. Frontmatter parsing, git
  sources pinned to a resolved commit, size/file caps and path-traversal
  validation are included.
- **Per-harness installers**: native `SKILL.md` copies for Claude Code, Codex,
  OpenCode and Antigravity, with user and project roots detected, per-machine
  enable/disable, upgrade-in-place and a `.h4rn-managed` JSON marker. A
  user-owned directory is never overwritten or removed; Codex and Antigravity
  share `.agents/skills` through the marker's harness list.
- **Import**: preview and commit scans of harness directories with
  content-hash dedupe, duplicate detection and conflict rows for a different
  version of the same name.
- **Cross-machine sync**: `h4rn-connect` endpoints `POST /v1/skills/sync/push`
  and `/pull`, Postgres migrations `0003_skills.sql`, envelope encryption at
  rest, version vectors with last-writer-wins and conflict surfacing, pull
  cursors and tombstones. The daemon refuses to upload a bundle the secret
  scanner flags and reports `Blocked` with a file/line hint.
- **Protocol**: `SkillsList/Add/Update/Remove/SetEnabled/ImportPreview/
  ImportCommit/Conflicts/ResolveConflict/Diff/SyncNow`, response bodies
  `Skills`, `SkillAdded`, `SkillDetail`, `SkillsImportPreview`,
  `SkillConflicts`, `SkillDiff`, `SkillSyncStatus`, plus transient
  `SkillsChanged` and `SyncStatus` events. TypeScript bindings regenerated.
- **Daemon glue**: `AppState.skills`, all request handlers, transient event
  forwarding, and a `ConnectClient` implementation of `SkillSyncApi`.
- **Docs and tests**: `docs/skills.md`, ADR-034/035, hermetic tests for
  frontmatter, hashing, installers, import, conflicts and secrets, a real
  Claude Code skill-pickup test behind `--ignored`, and two-registry sync tests
  run against real Postgres by `scripts/test-connect.sh`.

### Phase 4 — MCP hub

- **One hub per daemon** (`h4rn-mcp`): a loopback streamable-HTTP endpoint at `/mcp` speaking
  revisions `2025-06-18`, `2025-03-26` and `2024-11-05`, with per-thread bearer tokens stored as
  BLAKE3 digests, scopes for server and tool narrowing, `Mcp-Session-Id` handling and `DELETE`
  revocation.
- **Namespacing and providers**: `server__tool` names with deterministic `_2`/`_3` collisions, a
  reserved `h4rn` namespace and the `ToolProvider` extension point behind the built-in
  `h4rn__echo`.
- **Upstreams**: stdio, streamable HTTP and legacy SSE with lazy start, health ticks, restart
  backoff, capability caching, list-changed invalidation, timeouts, UTF-8-safe output caps and
  cancellation.
- **Durable configuration**: `mcp.db` registry for transports, enable matrices, imports and
  shares; environment variables and headers stored only as references, with values in the OS
  keychain or an encrypted-file fallback.
- **Native import**: Claude Code (`~/.claude.json`, `.mcp.json`), Codex (`config.toml`),
  OpenCode (`opencode.json`) and Antigravity (`mcp_config.json`), with a conflict preview and
  `KeepMine`/`UseTheirs`/`Rename`/`Skip` resolution.
- **Cross-machine sharing**: owner-enforced policies (allowed tools, confirmation, allowed
  devices), a second secure `/secure-mcp` tunnel carrying JSON-RPC, local audit of every remote
  call, and no credential forwarding.
- **Harness injection**: Claude, Codex, OpenCode and Antigravity receive the endpoint and bearer
  token per session; the token never appears in argv.
- **Protocol and events**: `ClientRequest::Mcp` with the full MCP operation set, legacy request
  mapping, `McpServers`/`McpServer`/`McpImportPreview`/`McpTools`/`McpCall` responses and
  transient `McpServerStatus`/`McpToolCalled` events on `Topic::Mcp`.
- **Docs and tests**: `docs/mcp.md`, ADR-036/037, real stdio-fixture and two-daemon tunnel tests,
  secret non-leak tests, and ignored real Claude/Codex injection tests (`h4rn__echo`).
### Phase 4 — cross-harness subagents

- **Child threads** (`h4rn-daemon`): `spawn_subagent` creates a normal thread
  with `parent_thread_id` and a pre-allocated `SubagentId`, so delegation reuses
  the journal, resume, usage and approval machinery. `Delegated` items and
  `SubagentSpawned`/`SubagentUpdated`/`SubagentFinished` events project the
  parent's view; child rows stay out of the top-level list and inbox.
- **Supervisor**: one daemon-wide watcher enforces turn, wall-clock and token
  budgets, maps terminal turns to `completed`/`failed`/`cancelled`/
  `budget_exceeded`, folds the last assistant text, usage and changed files into
  a result, and cleans worktrees on settle. Nesting is capped at depth 2 by
  default and harness availability is checked against the installed catalog.
- **Isolation and context**: shared workspace or a git worktree under
  `<data_dir>/subagents/<id>/worktree` on `h4rn/sa-<short id>`; context handoff
  is none, a caller summary, or selected workspace files (128 KiB cap, path
  confinement).
- **Approvals**: a child inherits the parent runtime mode; its approvals are
  mirrored to the parent as `sa:<id>` with `[Subagent]` attribution and either
  side answers both. Settling a child clears stale mirrored hands.
- **MCP tools**: `h4rn__spawn_subagent`, `get_subagent_status`,
  `get_subagent_result` (bounded wait), `cancel_subagent` and `list_subagents`,
  scoped by the parent session token. The registry now supports multiple
  providers per namespace so these coexist with `h4rn__echo`.
- **Protocol**: `ClientRequest::Subagent { SubagentRequest }`,
  `SubagentView`/budget/context/result types, `ThreadSummary.parent_thread_id`,
  `ThreadFilter.include_children`, `ResponseBody::Subagents/Subagent`,
  `ApprovalRequested.subagent_id`, and TypeScript bindings.
- **Docs and tests**: `docs/subagents.md`, ADR-038/039, unit tests for budgets
  and depth, an MCP-HTTP integration test with `FakeHarness` parent and child,
  and an ignored real Claude Code → Codex delegation test.
- **Metering, resume and durability**: child turns are metered with
  `parent_thread_id`, and `GetUsage`/reports accept `include_children` to roll a
  delegation tree into the parent's totals. Token budgets enforce the ledger's
  metered totals and wall-clock excludes time paused for a resume. A limit-hit
  child becomes `scheduled`, arms auto-resume and is mirrored to the parent
  instead of failing. Supervisor records persist in `subagents.db`, so the
  delegation card, status and result survive a daemon restart.

### Phase 5 — metering and auto-resume

- **Ledger** (`h4rn-meter`): durable, append-only SQLite rows per turn with
  input/output/cached read/cached creation tokens, cost and provenance, TTFT,
  TPS excluding tool time, generation and wall time, timestamps, workspace,
  machine, account, harness, model, provider and raw payload. Prices are a
  deterministic estimate when the harness reports no cost; unknown models stay
  visibly unpriced.
- **Metering**: per-turn observation of harness usage, first-token TTFT, tool
  call intervals, `TurnCompleted` accounting and a live `UsageTick` throttled to
  about one per second. Reports aggregate per thread, workspace, machine or
  globally, with optional hour/day buckets and thread/workspace/machine/model/
  harness grouping.
- **Proxy usage**: optional ingestion of CLIProxyAPI `/v8/management/performance`
  rows with stable ids, deduplicated against self-metered turns by
  `(thread_id, run_id)`, correlation id or same provider/model within two
  minutes. Documented in [`docs/metering.md`](docs/metering.md).
- **Limits and resets**: `LimitHit` records harness, provider/account, model,
  reset time, consumption and message; the UI can read limits, countdowns and
  reset history.
- **Auto-resume**: schedules at the provider reset plus deterministic jitter,
  capped exponential backoff with an explicit reason when the reset is unknown,
  persisted schedules across restarts, `CancelResume` and `ResumeNow`, thread
  stays Working with `AgentState::Scheduled`, queued input held, resumed turn
  uses a configurable prompt, and optional proxy failover recorded visibly on
  the schedule.
- **Protocol and daemon**: `GetUsage`, `GetLimits`, `ListResets`, `CancelResume`,
  `ResumeNow`, `SetAutoResumePolicy`; ephemeral `UsageTick`, `LimitStatus` and
  `ScheduleChanged` frames; daemon handlers, meter assembly and background
  proxy-ingest/usage-sync loops.
- **Sync**: idempotent batched ledger sync to h4rn-connect (`row_id` unique per
  account), migration `0004_usage_sync.sql`, `POST /v1/usage` and
  `GET /v1/usage/aggregate` with real Postgres aggregation.
- **Tests**: ledger math, price provenance, dedupe, scheduler restart/cancel/
  resume-now/failover, lifecycle while scheduled, a FakeHarness
  limit-hit→scheduled→resumed end-to-end test, Postgres sync idempotency and
  aggregate buckets.
- **Subagent rollup**: ledger rows carry `parent_thread_id`; `GetUsage`'s
  `include_children` folds a parent's child turns into its totals, and subagent
  token budgets enforce the same metered counts.
- **Docs**: [`docs/metering.md`](docs/metering.md) defines every metric, its
  source and the dedupe rule.

### Phase 5 — CLIProxyAPI

- **Proxy crate** (`h4rn-proxy`): profiles, capability probes, three-shape model catalogue,
  per-harness env/config recipes, credential health and failover selection, with secrets behind a
  narrow `SecretStore` trait.
- **Profiles**: multiple profiles with one default, per-profile/per-harness toggles and an optional
  per-toggle default model. The default profile wins when its toggle is on; otherwise profiles are
  tried in creation order. Metadata is a `0600` JSON file that never contains a key.
- **Feature detection**: probes only, never version strings. `HEAD /healthz`, a keyless management
  probe for `X-CPA-*` headers, authenticated route probes (usage queue, legacy usage, v8 config with
  ETag, fork performance, credentials verify, auth files, quota providers) and header-selected model
  shapes. Capabilities and catalogues are cached for five minutes and invalidated by writes or a
  failed read.
- **Models and aliases**: `/v1/models` is read once in the OpenAI shape and once with
  `Anthropic-Version` for the Claude shape, plus `/v1beta/models`; entries merge by id with
  provenance. Management-config aliases (`oauth.model-alias`, `openai-compatibility`,
  `api-keys.<provider>`) are merged when a management key is available, without copying secrets.
- **Per-harness routing**: Claude Code (root URL, token, model discovery), Codex
  (`model_providers` with `env_key` and `wire_api`), OpenCode (generated `OPENCODE_CONFIG_CONTENT`)
  and Antigravity (marked unverified). Overrides are applied through
  `SessionSpec.env_overrides`, so keys never enter `argv`.
- **Health and failover**: credential cooldowns from `auth-files` exposed as `ListProxyLimits`;
  `PickProxyFailover` implements `same_family_first`, `account_first` and `any_model`, honouring
  exclusions and active cooldowns.
- **Protocol and daemon**: new `h4rn-protocol::proxy` wire types, nine client requests, response
  bodies, ephemeral `ProxyEvent` server frames, a keychain-or-encrypted-file `DaemonSecretStore`,
  daemon wiring and session-start override application.
- **Tests**: wiremock coverage for upstream/fork probes, 404/401/403 management and client outcomes,
  header-selected shapes, ETag, aliases and secret redaction; golden environment/config tests for
  every harness; an ignored live test that runs a real Claude Code turn through a proxy and asserts
  the reply.
- **Docs**: [`docs/cliproxyapi.md`](docs/cliproxyapi.md) covers setup, the upstream-vs-fork
  capability matrix and the per-harness override table.

### Phase 6 — forges

- **Provider-agnostic forge layer** (`h4rn-forge`): one `Forge` trait with
  GitHub (REST, plus GraphQL review threads and a REST fallback), GitLab REST
  v4, and a shared Gitea/Forgejo API v1 client. Normalised PRs, diffs, review
  threads (path/line/side/resolved), general comments, checks/pipelines and
  review state live in `h4rn-protocol::forge`.
- **Repository detection** from ssh, scp-like and https git remotes, with
  credential redaction, nested GitLab namespaces, and explicit
  `forge-hosts.json` mappings for GitHub Enterprise, self-hosted GitLab,
  Gitea/Forgejo and ssh aliases; unknown hosts are never guessed.
- **Accounts and auth**: least-privilege PATs validated before storage, GitHub
  OAuth device flow (`H4RN_GITHUB_CLIENT_ID`), and explicit ask-then-import from
  `gh auth token` / `glab auth status --show-token`. Tokens live in the OS
  keychain or the encrypted-file fallback; they never reach the wire, logs or
  audit.
- **Daemon wiring** for `ForgeListAccounts`, `AddAccount`, `RemoveAccount`,
  `DetectRepo`, `ListPrs`, `GetPr`, `GetPrDiff`, `ListPrComments`, `ListChecks`,
  `Reply`, `Comment`, `OpenPr` and `HandPrToAgent`; PR writes are recorded in
  `forge-audit.jsonl`.
- **Checks polling** with backoff (`H4RN_FORGE_POLL_SECS`) and a transient
  `forges_checks_updated` event, per-account request budgets
  (`H4RN_FORGE_RPM`), `retry-after`/`x-ratelimit-reset` handling, GitHub ETag
  revalidation and bounded pagination.
- **Agent handoff** (`pr_context_for_agent`): unresolved threads, failing
  checks and diff stats rendered as compact markdown for a new or existing
  thread.
- **Docs and tests**: `docs/forges.md` (setup, scopes, self-hosted URLs,
  capability matrix), wiremock coverage for all three API shapes, a real Docker
  Gitea/Forgejo run via `scripts/test-forges.sh`, and an ignored read-only live
  GitHub test.

### Phase 3 — connect

- **Relay service** (`h4rn-connect`): axum + Postgres, self-hostable image and compose stack
  (`deploy/Dockerfile`, `deploy/docker-compose.yml`, `deploy/.env.example`), optional local
  OrbitID profile, `/healthz`, `/readyz`, JSON errors as `{code, message, hint}`, optional
  static web serving, CORS and per-IP rate limits.
- **OIDC login**: authorization code + S256 PKCE via `openidconnect` with a stored nonce,
  device authorization grant for daemons, `userinfo` fallback for thin ID tokens, refresh and
  revocation, and the OrbitID quirks documented in `docs/research.md` §9 (now §7 of `docs/research/orbitid.md`).
- **Sessions and devices**: h4rn-signed EdDSA access tokens plus rotating refresh tokens
  bound to the device's Ed25519 key through DPoP-style proofs with a per-request nonce; refresh
  rotation is single-flight per family with a 30-second idempotent successor window and
  family revocation on reuse outside it; device revocation ends its sessions.
- **Pairing**: `h4rn://pair?...` QR creation and same-user single-use claims, five-minute
  expiry, rate-limited attempts, daemon notification on claim and revoke, and machine host
  lists including WSL entries.
- **Relay WebSocket**: authenticated `/relay` for daemons and clients, opaque
  `RelayFrame { conn_id, kind, payload }` routing by connection id, pairing enforcement,
  bounded per-peer queues, payload-blind metadata logs and presence broadcasts.
- **Data and audit**: Postgres migrations for users, identities, auth flows, sessions,
  devices, machines/hosts, pairings, presence, envelope-encrypted secrets, audit log, device
  authorizations and the usage ledger; `/v1/me`, devices, machines, pairings, audit, usage and
  auth routes.
- **Shared wire types** (`h4rn-protocol::connect`) and regenerated TypeScript bindings.
- **Docs and tests**: `docs/self-hosting.md`, ADR-028–030, unit tests for pairing hashes,
  proof/envelope/crypto, refresh classification and relay routing/backpressure, plus real
  Postgres integration tests run by `scripts/test-connect.sh` and an optional live OrbitID
  test behind `--orbitid`.

### Phase 3 — remote access glue

- **Daemon login** (`h4rnd login --connect`, `h4rnd logout`): OIDC device
  authorization grant with a printed verification URL and user code, device
  registration with the daemon's transport keys, host and address publishing,
  and credentials in the OS keychain with an encrypted-file fallback
  (ChaCha20-Poly1305, `0600` sibling key) for headless Linux and WSL.
- **Authenticated relay connector**: a persistent, DPoP-proofed `/relay`
  WebSocket with exponential backoff, JSON `RelayFrame`/binary transport
  adaptation, 30 s presence pings, `DevicePaired` allowlisting and
  `DeviceRevoked` session drops. Fixed `http(s)` to `ws(s)` relay URL
  conversion.
- **Pairing CLI** (`h4rnd pair`, `--direct`): connect pairing rendered as a
  terminal QR plus `h4rn://pair` URL, and a connect-free `IKpsk2` flow whose
  QR carries LAN/tailnet candidates, the daemon key and a single-use PSK
  picked up by the running daemon.
- **Tailscale**: best-effort detection through `tailscale status --json` /
  `tailscale ip -4`, `tailscale = auto|off`, optional secure-listener bind on
  the tailnet address, and address advertisement ordered LAN, tailnet,
  relay.
- **Remote-action audit**: `thread.created`, `terminal.opened` and
  `file.written` written locally to `remote-audit.jsonl` and mirrored
  best-effort to `POST /v1/audit`.
- **Connect additions**: machine address candidates (`PUT
  /v1/machines/{id}/addresses`, migration `0002_machine_addresses.sql`) and
  the audit-ingest route.
- **Transport fixes for multi-path remote sessions**: one application-frame
  and one command channel per logical session, resumed paths that attach
  without a second loop, authoritative session close on a peer `Close`
  control, persisted allowlists, and resume-ticket handling.
- **Tests and docs**: `crates/h4rn-daemon/tests/remote.rs` with
  `scripts/test-remote.sh` (Postgres, relay and OrbitID in Docker: device
  grant, pairing, relay-only thread creation, direct→relay failover under
  2 s, revocation and audit), plus updates to `docs/transport.md` and
  `docs/self-hosting.md`.

### Phase 3 — encrypted multipath transport

- **Noise E2E per path** (`h4rn-transport/src/noise.rs`):
  `Noise_IK_25519_ChaChaPoly_BLAKE2s`, with `IKpsk2` for one-time pairing,
  X25519 device identity plus Ed25519 signing key, daemon key pinning from the
  pairing payload, an explicit allowlist/revocation policy, rekey budgets and a
  session-bound prologue.
- **Path-agnostic reliable session** (`src/session.rs`, `src/wire.rs`): 20-byte
  clear packet header, 40-byte encrypted record header, per-direction 64-bit
  sequences, cumulative ack plus 64-bit bitmap, bounded retransmit buffer,
  fragmentation/reassembly, backpressure, 256-byte padding buckets, and an
  opaque resume token carried inside the encrypted `Open` record.
- **Client multipath engine** (`src/engine.rs`): parallel Noise probes for
  direct, Tailscale and relay candidates, health pings, smoothed RTT, immediate
  failover, hysteretic switch-back, and a transient `TransportStatus` event.
- **Daemon `/secure` listener** (`h4rn-daemon`): `SecureService` over
  WebSockets, a `SecureSocket` adapter that feeds the existing protocol loop,
  detached-session resume, fail-closed `404` when disabled, and a `403` for
  plaintext `/ws` on non-loopback binds. Enabled with `H4RN_SECURE=1` and
  optional `H4RN_PAIRING_PSK`.
- **wasm client** (`h4rn-transport-wasm`, `apps/ui/src/gen/transport-wasm`):
  the same core compiled to `wasm32-unknown-unknown` with a `wasm-bindgen`
  API, plus `apps/ui/src/lib/client/secure.ts` implementing the UI `Transport`
  interface. TypeScript owns only sockets, timers and persisted opaque tokens.
- **Protocol bindings**: `TransportStatus`, path/session enums and the
  `transport_status` event, with regenerated TypeScript bindings.
- **Tests**: handshake, revoked key and PSK pairing; loss/reorder/duplication;
  failover without loss or duplication in under 2 s; hysteretic switch-back;
  resume across reconnect; a real daemon Noise `CreateThread` with
  `FakeHarness`; and a wasm handshake smoke test.
- **Docs**: ADR-028/029/030 and [`docs/transport.md`](docs/transport.md)
  covering protocol, threat model and failover.

### Phase 3 — mobile

- **Android/iOS shell** (`apps/mobile`): Tauri v2 app `dev.h4rn.app` that loads the same React
  bundle as desktop, with min SDK 26, target SDK 37, iOS 16, scaffold icons and the `h4rn://`
  URL scheme. Native customisations live in `apps/mobile/native/android/` and are copied over
  the ignored generated project.
- **Pairing** (`apps/ui/src/lib/platform/mobile.ts`): a mobile-only adapter added with one import
  in `main.tsx`. It accepts `h4rn://connect?daemon=…&token=…` on cold and warm starts, scans
  pairing QR codes through `tauri-plugin-barcode-scanner`, stores the pairing in the Android
  Keystore and localStorage, and keeps the token out of the URL. Desktop and browser builds are
  unchanged.
- **Keystore secret store** (`SecretStorePlugin.kt`): AES-256/GCM key in the Android Keystore
  behind `secret_get` / `secret_set` / `secret_delete`; invalidated keys are dropped so the app
  can pair again. iOS returns an explicit unimplemented error rather than falling back to
  plaintext.
- **Native integration**: edge-to-edge window with `env(safe-area-inset-*)`, hardware back mapped
  onto WebView history, and a network security config for the cleartext candidates. It originally
  allowed loopback and emulator host aliases in release (LAN hosts only in debug); G2 below widened
  the release base config to the LAN and tailnet candidates the daemon actually serves.
- **Build pipeline** (`scripts/mobile-android.sh`): `init`, `build`, `install`, `run`,
  `screenshot`, `logs` and `daemon` commands. Builds one debug APK per ABI (x86_64 for the
  emulator, aarch64 for phones); `run` starts a fake-harness daemon, wires
  `adb reverse tcp:47800 tcp:47800`, launches through a pairing deep link, screenshots and dumps
  logcat.
- **CI**: `mobile-android` builds both APKs on Linux with Temurin 21, SDK 36 and NDK
  27.1.12297006; `mobile-ios` builds an unsigned simulator app on `macos-latest`. TestFlight
  signing requirements and the current Android/iOS limitations are documented in
  `docs/mobile.md`.
- **Checked on the Android emulator**: a debug APK was built, installed and launched against a
  fake-harness daemon. Screenshots captured between 11:50 and 11:57 show the connect screen, the
  online inbox and a fake-harness thread, and logcat was checked for WebView, Tauri and Keystore
  errors (`apps/mobile/screenshots/`). The QR-scan permission prompt, Keystore cold-start reuse,
  hardware back and notched safe-area layout were not exercised. CI builds both APKs but does not
  run the UI; iOS is built only as an unsigned simulator app.

### Phase 2 — more harnesses, terminal, attachments and IDE mode

- **Codex adapter** (`h4rn-harness/src/codex.rs`): long-lived `codex app-server` sessions over
  newline-delimited JSON-RPC with `initialize`, `thread/start`/`thread/resume`, `turn/start`,
  server-initiated approvals, MCP injection through the thread config, provider/base-URL
  overrides, interrupt and process-group shutdown.
- **OpenCode adapter** (`h4rn-harness/src/opencode.rs`): HTTP + SSE sessions against the local
  `opencode` server, model/provider config via `OPENCODE_CONFIG_CONTENT`, permission rules per
  runtime mode, approvals, MCP registration and prompt file parts.
- **Antigravity adapter + ACP client** (`h4rn-harness/src/antigravity.rs`, `acp/`): Agent Client
  Protocol over stdio for Google Antigravity, with capability negotiation, streaming
  updates, permission requests, image/resource prompt content, usage mapping and session
  resume.
- **PTY terminal** (`h4rn-vt`, `h4rn-daemon/src/terminal/`, `apps/ui/src/features/terminal`):
  daemon-owned PTYs with credit-based binary output framing, resize/ack flow control,
  ANSI screen snapshots on attach, multiple viewers per terminal, and an xterm.js pane that
  survives reconnects.
- **Attachments** (`h4rn-protocol/src/blob.rs`, `h4rn-daemon/src/blobs/`,
  `h4rn-harness/src/attachments.rs`, `apps/ui/src/features/attachments`): BLAKE3
  content-addressed blob store with chunked streaming upload, resume, range downloads,
  thumbnails, dedupe and refcount GC; composer tray, picker, lightbox and transcript
  rendering; a shared per-harness delivery matrix (Claude native image blocks, Codex
  `localImage` paths, OpenCode `file://` image parts, ACP image blocks when negotiated,
  `@path` mentions otherwise).
- **IDE mode** (`h4rn-protocol/src/fs.rs`, `h4rn-daemon/src/fs/`, `apps/ui/src/features/ide`):
  workspace-scoped file tree, editor tabs, search, file watching, create/rename/trash/restore
  and git diffs backed by a daemon-side fs/git service with etag write-conflict detection.
- The daemon now routes both binary stream types — PTY input and blob upload chunks — over
  one WebSocket, and the UI client dispatches both while keeping transient fs events out of
  the durable event cursor.

### Phase 1c — protocol gaps closed

- Added `ProtoErrorCode::NotImplemented` and replaced the daemon's
  `Unsupported`-plus-message-prefix workaround.
- `CreateThread` now returns `thread_created` (`thread_id`, `turn_id`, summary) and
  `SendMessage` returns `message_accepted` (`thread_id`, `turn_id`, `seq`), so the UI reconciles
  optimistic rows without guessing.
- Every thread-scoped event carries `thread_id` (and `turn_id` where applicable);
  `ItemCompleted` nests its `item`. The UI no longer infers ownership from the last event.
- `RespondApproval` carries the selected `ApprovalOption.id`, and the daemon broadcasts
  `approval_resolved` with the option and answering device; every UI resolves from the stream.
- Documented `Event.seq` as a durable, daemon-global cursor. `Thread.events` is now
  `SeqEvent[]`, `Subscribe` accepts `since_seq`, and the client resumes a gap-free global replay
  across reconnects (ADR-003 note).
- `CreateThread` accepts `runtime_mode` (`approval_required`, `auto_accept_edits`,
  `full_access`) and optional `worktree`; the Claude adapter maps runtime mode to
  `--permission-mode`. Worktree creation returns `not_implemented` for now.
- Added `AgentState::Queued`, `Scheduled` and `Unreachable`, with matching UI labels and glyphs.
- The daemon resolves harnesses through `h4rn_harness::registry::builtin_adapters()`, injects
  `FakeHarness` only under `H4RN_FAKE_HARNESS=1`, persists `session_id` for `--resume`, reports
  real `last_turn` usage, and surfaces `stderr_tail` on crashes.
- Added a real Claude Code daemon e2e (`crates/h4rn-daemon/tests/e2e_claude.rs`, ignored by
  default) and a Playwright UI e2e driving `h4rnd serve` with the fake harness.

### Phase 1d — desktop shell

- `apps/desktop`: Tauri v2 shell that starts the bundled `h4rnd` daemon as a sidecar when
  `127.0.0.1:47800/healthz` is not answering, reads its access token with `h4rnd token`, and
  loads the UI with `?daemon=<ws_url>&token=<token>`. The token never reaches a log.
- Windows WSL hosts: `daemon_endpoints()` lists `wsl.exe -l -q` distributions (UTF-16 output
  decoded) and, when one is activated, starts
  `wsl.exe -d <distro> -- h4rnd serve --bind 127.0.0.1:47801`, reachable through WSL2
  localhost forwarding.
- Narrow IPC surface (ADR-001): `daemon_endpoints`, `open_external` (http/https/mailto only),
  and keychain `get`/`set`/`delete` through the OS credential store (ADR-016). Capabilities
  grant only core APIs and scoped link opening.
- Window remembers size and position (`tauri-plugin-window-state`), opens at 1440x900 with a
  960x600 minimum, keeps the native title bar, follows the system light/dark theme, and stays
  hidden until a daemon endpoint is chosen.
- Bundles: MSI + NSIS on Windows, DMG/APP on macOS, AppImage/DEB on Linux; `h4rnd` ships as an
  `externalBin` sidecar. On exit the shell stops only the daemon it spawned.
- `scripts/desktop-build-windows.sh` mirrors the repo to a Windows-local path, builds
  `h4rnd.exe` and the Tauri sidecar, runs `cargo fmt --check` and `cargo clippy -D warnings`,
  produces the installers, and verifies the packaged app end-to-end (sidecar health check,
  window screenshot, clean teardown).

### Added

- Cargo workspace (edition 2024, resolver 3) with pinned dependency versions and
  `rust-toolchain.toml`, `rustfmt.toml` and `.editorconfig`.
- `h4rn-protocol`: string-newtype IDs (UUID v7), `ClientFrame`/`ServerFrame`, the full
  `ClientRequest` surface (including placeholder terminal, filesystem, MCP, skills, proxy, usage
  and forge requests), `Event`, the ten `AgentState` values, `ThreadTab`, `ThreadSummary`,
  `HarnessKind`, usage/approval/tool-call types, and binary PTY framing.
- Generated TypeScript bindings under `apps/ui/src/gen/` with a barrel and
  `scripts/check-bindings.sh` drift check.
- `h4rn-core`: the ADR-004 lifecycle (`apply(state, event)`, `tab_for(state, now, settings)`)
  with Working/Done/Settled placement, manual override and pins, snooze wake rules, and 24-hour
  auto-settle. Event store trait with SQLite and in-memory backends, embedded migrations.
- `h4rn-harness`: async `Harness`/`HarnessSession` trait, normalized `HarnessEvent` stream,
  `FakeHarness`/`FakeSession`, and a reusable test spec.
- Compiling skeletons with tests for `h4rn-daemon`, `h4rn-connect`, `h4rn-transport`, `h4rn-vt`,
  `h4rn-mcp`, `h4rn-skills`, `h4rn-proxy`, `h4rn-meter` and `h4rn-forge`. The relay serves
  `/healthz`.
- Tauri v2 desktop and mobile shells (workspace-excluded) with deep-link, opener, dialog and
  mobile barcode-scanner plugins, capabilities and placeholder icons.
- UI scaffold: React 19, Vite 8, TypeScript strict, Tailwind v4, design tokens and fonts from
  `DESIGN.md`, shadcn primitives (button, badge, input, textarea, separator, skeleton, tabs,
  dialog, command, sheet, tooltip, scroll-area, dropdown-menu), `motion`, `thinking-orbs` and
  `blobatar`, plus a placeholder shell.
- `apps/web` static publish step.
- GitHub Actions CI: Rust format/lint/test, bindings drift, UI typecheck/lint/test/build, Tauri
  desktop compile check, and a Docker image build.
- `deploy/Dockerfile` and `deploy/docker-compose.yml` for the relay.
