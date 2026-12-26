# What is left after the t3code comparison

Written 2026-12-26, for the code at `9cdc0c2ec`: pull requests #383 and #384 (12 features) are both merged.
Every feature chosen from the comparison is in one of the two. This page lists what remains.

"Before" says whether the bug was already in 2.9.1. The bugs were found by reading the code and checked
there again for this page; none was reproduced in a running app. The letters at the end of an item are
the reviewers' own ids. Small nits that nobody would act on are left out.

## 1. What you have to do

### Release

1. **Nothing for #383 on phones.** Its interface was published over the air on 2026-12-26 for phones on
   the 2.9.0 and 2.9.1 apps. They download it the next time rein opens and use it from the start after that.
2. **Make a release** with a `v*` tag ([release steps](../release.md#2-versioning-and-tagging)).
   #384 changes the phone's native code, so the release builds new Android and iOS apps. Phones get
   #384's interface only with that store build. Later interface updates from `main` also wait for it.
3. **Release the new builds in both stores.** The workflow uploads to Google Play's internal track and
   to TestFlight. Going further than that is up to you.
4. **Update your rein-connect relay** to the new image. Muting finished turns on a phone needs it. The
   relay updates its own database.
5. **Update your own computers**, the headless ones too. New features stay hidden for a computer that
   runs an older version.

A `v<version>-rc.1` tag first is a full rehearsal that does not become the latest version.

### Try by hand

CI builds and tests the code, but nobody has used these on a real device or service.

| Where | What to try |
| --- | --- |
| macOS | Click into a Browser tab, then `⌘K`, `⌘L`, `⌘R`, `⌘W`, `⌘F`; copy, paste and typing must still reach the page. Download a file. Press `⌘Q` while an agent works. |
| Windows | The same Browser tab checks with Ctrl, plus AltGr characters. Copy and paste in the terminal. Clear a worktree that an editor has open. |
| Android | Share a link, a screenshot and a large file into rein. **Take photo**. Share a picture out. Back with a sheet, a menu and the terminal open. |
| iPhone | Share or save a picture from the viewer. Dictate for some minutes. Scroll the terminal and press `Ctrl`, then `C`. |
| Phone alerts | Mute finished turns on one phone. Approvals must still arrive, and on Android "Working" must go away. |
| MCP sign-in | Sign in to a real server that needs OAuth, once on the computer and once from a phone. |
| Pull requests | A real merge and a real approval from rein, on a repository where a mistake does no harm. |
| Two windows | Open the same new-thread draft in two real windows. Edit it in both, then use **Start** and `⌘S`. |
| Update over the air | After the store build is installed, follow the [five steps for a real phone](../mobile-ota.md#needs-a-device-test), including the broken update that must roll back. |

## 2. Known bugs that can wait

### Subagents on another computer

These need a follow-up to a finished subagent that takes long to start there, for example because its
worktree has to be checked out again. Start in `crates/rein-daemon/src/subagents/follow.rs`.

- **Stop is lost.** You press Stop while the follow-up is still starting. The other computer answers that
  the earlier run is already over, and the new run starts anyway.
  - *Before:* yes.
  - *Fix:* remember the stop, and send it as soon as the follow-up is accepted. (X2)
- **The old answer comes back as the new one.** The link drops while the follow-up is starting. After it
  returns, the subagent can show the earlier result as finished while the new run still works.
  - *Before:* yes, and more often.
  - *Fix:* the other computer answers questions about that subagent only once the follow-up has started
    or failed. (X1)
- **A refusal can go missing.** The follow-up is refused at the very moment the 30-second wait ends. You
  read "has not answered yet", and the subagent goes back to its earlier result with no reason.
  - *Before:* late refusals were always lost.
  - *Fix:* decide whether the refusal is late by whether it could be delivered. (X7)
- **The time shown is too long.** It counts from the subagent's first run, not from the follow-up.
  - *Before:* yes.
  - *Fix:* reset the clocks in `replace_remote_run`, as `followup.rs` does for a local one. (Y5)

### Drafts, files and shares

Most of these need the same new-thread draft open in two windows. UI paths are under `apps/ui/src`.

- **"Reopen it to see it" does not work the obvious way.** The notice says another window changed the
  draft. Picking the same project again loads nothing. Switching to another project and back does.
  - *Before:* no, the notice is new.
  - *Start in:* `features/newThread/NewThreadView.tsx`.
  - *Fix:* give the notice a button that loads the draft. (F2)
- **A file from the other window disappears.** Window A starts a draft with a file. Before the start is
  confirmed, window B adds another file to that draft. When A's start succeeds, B's file is gone.
  - *Before:* yes.
  - *Start in:* `takeFiles` in `features/attachments/use-attachments.ts`.
  - *Fix:* remove only the sent files from the list as it is stored by then. (G2)
- **A stashed prompt with an old file cannot start.** The computer deletes unsent uploads after about a
  day. Bring back an older prompt and press Start within ten minutes: rein skips its check, and the start
  is refused because the file is missing.
  - *Before:* yes, when you brought it back yourself. Now rein also stashes drafts by itself.
  - *Start in:* `restoreAttachments` in the same file.
  - *Fix:* mark files from the stash as "not checked yet". (A33)
- **Half of a draft is shown.** After a start in the background, the box can show the words another
  window saved without their files, and Start then sends the words alone.
  - *Before:* in part; files were already out of date there.
  - *Start in:* `features/newThread/NewThreadView.tsx`.
  - *Fix:* load the whole draft at that point, not only its words. (F4)
- **A share lands under words that were just sent.** On Android, you press Start while a share for that
  same draft is still being read. The sent words stay in the draft, with the share below them.
  - *Before:* no, shares are new.
  - *Start in:* `features/share/flow.ts`.
  - *Fix:* treat a draft that is starting as taken, so that the share goes to the stash. (E4)
- **A failed share keeps using memory.** You replaced the draft while a share was being read, and one of
  its files fails to upload. The files stay in memory, unseen, until the app reloads. Nothing is lost.
  - *Before:* no.
  - *Start in:* `stashShare` in `features/share/flow.ts`.
  - *Fix:* stop the uploads and drop that hidden list, without telling the phone that the files are safe. (A34)
- **A wrong "changed in another window" notice.** It can appear for a draft older than 30 days, or with
  more than 50 drafts that hold files. In the second case the files also leave the box.
  - *Before:* the limits yes, the notice no.
  - *Start in:* `loadNewThreadEntry` in `lib/drafts.ts`, and `features/attachments/persistence.ts`.
  - *Fix:* clear out old drafts before noting what was loaded, and note what this window removed itself. (F5, F6)
- **A removed file comes back.** This only affects drafts with files saved by an old version of rein. One
  window removes the file, and another window that had it loaded puts it back.
  - *Before:* the file stayed on screen, but was not saved again.
  - *Start in:* `reopenTray` in `features/attachments/use-attachments.ts`.
  - *Fix:* remember the ids given to old items when they are loaded. (A38)

### File rewinds that were interrupted

File rewind is a Labs switch and off by default. These also need the daemon to stop in the middle of a
rewind, and the worktree to be removed before the next start. They are rare, but the first two can
overwrite newer work.

- **A subagent's follow-up can meet an old rewind.** The follow-up checks the subagent's worktree out
  again and works there. The next start of rein can write the old files over that work.
  - *Before:* yes. It is a little easier to reach now, because finished subagents keep unsaved work.
  - *Start in:* `crates/rein-daemon/src/subagents/followup.rs`, before `reattach`.
  - *Fix:* set the old rewind aside first, as threads already do, and refuse the follow-up if that fails. (O1, A78)
- **The same for a thread, when a file cannot be read for a moment.** If rein cannot list or read its
  saved rewinds just then, it goes on as if there were none.
  - *Before:* no; rein did not bring worktrees back by itself.
  - *Start in:* `pending_journals` in `crates/rein-daemon/src/rewind.rs`.
  - *Fix:* before a checkout, treat a failed read as an error; only a missing folder means "none". (A77)
- **One leftover file stops all cleanup of old snapshots.** Once a rewind was set aside, its
  `.json.aside` file keeps the snapshots of every thread until you delete it. The thread names the file,
  but does not say this. If a step fails halfway, the thread does not name it either.
  - *Before:* similar, but it could end by itself.
  - *Start in:* `prune` in `crates/rein-daemon/src/fs/snapshots.rs`, `set_aside` in `rewind.rs`.
  - *Fix:* keep only the snapshots that file needs, and report each file as soon as it is renamed. (O2, O3, A80)
- **A finished rewind is called interrupted.** The daemon stopped after the rewind was done but before its
  record was deleted.
  - *Before:* the leftover yes, the message no.
  - *Start in:* `rewind.rs` and `threads/checkout.rs`.
  - *Fix:* delete the record when the thread's log says the rewind completed. (O4)

### Worktrees

Paths are under `crates/rein-daemon/src`.

- **A subagent can start in an unfinished checkout.** The daemon stops while a follow-up checks the
  worktree out again. The next follow-up finds the folder and starts there, with files missing.
  - *Before:* possible, but there were fewer moments for it.
  - *Start in:* `take` in `subagents/worktree.rs`.
  - *Fix:* refuse a checkout without git's index, which git writes last. (A79)
- **A thread can go on in a checkout that another thread did not finish.** The files are there, but the
  checkout hook or the submodules may not have run, and nothing says so. It needs two threads with the
  same branch and folder, and one of these:
  - a new thread is still being set up there;
  - the drive was away, or the repository had moved behind a link, when the other thread moved to a project;
  - the unfinished checkout was moved by hand;
  - a third such thread exists, and you chose **Use it as it is** in one of the others. Here files can be missing, too.
  - *Before:* yes; rein then started in any folder at that path.
  - *Start in:* `present` and `told_by` in `worktrees/create/restore.rs`.
  - *Fix:* compare the checkout's own token with every unfinished one, instead of looking by path. Record
    an unfinished checkout by itself, not only on its thread. (A66, A69, A73 = Z1, A74 = Z2)
- **Remove anyway can miss a nested worktree.** Somebody moved a worktree into another one by hand, and
  its link to the repository is relative and now broken. Its files go after the ordinary confirmation,
  without the extra warning.
  - *Before:* no, rein refused to remove nested worktrees at all.
  - *Start in:* `verify_no_foreign_worktree` in `worktrees/mod.rs`, `led_to` in `worktrees/git/add.rs`.
  - *Fix:* count a broken relative link as "could not look through all of it". (A67)
- **An unfinished worktree can be missing in Settings.** Settings lists the worktrees in the short moment
  between rein's first note of a restore and the folder appearing, and drops the note.
  - *Before:* no, restores are new.
  - *Start in:* the listing in `worktrees/mod.rs`.
  - *Fix:* keep the row while the restore is not finished. (A64, X3)
- **Some messages could help more.**
  - `git status` can list files as untracked as well as deleted after an unfinished checkout; the text and
    [the guide](../worktrees.md) speak only of deleted ones. (X5)
  - A thread can name a copy of a thread, or one that moved away, as the place to choose. (Y4)
  - The strip above the message box can be out of date after the other thread moved. (Z5)
  - A checkout that is still running can be called unfinished. (Z6)
  - A copy of a locked worktree gets the advice to unlock the original, not to move the copy out. (Y3)
  - *Before:* no, these messages are new.
  - *Start in:* `worktrees/create/restore.rs` and `threads/checkout.rs`; for the last one, `worktrees/mod.rs`.
  - *Fix:* correct the words, prefer a thread that can act, and tell the app when a thread's choice changes.

### Skills, memory and MCP servers

An app that is up to date used to ignore live changes to these. It now applies them, so these older bugs
show more often. Paths are under `apps/ui/src/features`.

- **A skill's switch can jump back for a moment.** You switch two skills quickly. The list read after the
  first change arrives after you pressed the second, and shows its old position until the next read.
  - *Before:* no, the app ignored the change that starts the read.
  - *Start in:* `applySkillEvent` in `skills/store.ts`.
  - *Fix:* wait with the read while a switch is still being saved. (L3)
- **A skill's open details reset.** Any skill changes elsewhere, and the comparison, the chosen versions
  and an open question about removing the skill are gone.
  - *Before:* yes, on every reload of the list.
  - *Start in:* `SkillDetailsDialog` in `skills/SkillDialogs.tsx`.
  - *Fix:* reset when another skill is opened, not when the same one is read again. (A10)
- **One changed note reads every thread's memory again.** It asks once for each thread whose memory you
  looked at since you connected to that computer, so a long session sends many requests.
  - *Before:* yes, but the change that causes it was usually ignored.
  - *Start in:* `applyMemoryEvent` in `memory/store.ts`.
  - *Fix:* read only the thread on screen, once for several changes in a row, and the others when they
    are opened. (L4, A7)
- **More can stop working in the memory list.** The list is read again while the next page is on its way.
  The page is dropped, and the button stays off until you reload the app.
  - *Before:* yes, when you changed a filter at that moment.
  - *Start in:* `loadMoreMemories` in `memory/store.ts`.
  - *Fix:* clear `moreLoading` when a new first page is asked for. (A8)
- **An answered MCP approval can come back.** Another device answers the call just before you do, so your
  answer is refused. The app then shows the cards as they were before you pressed: the answered one is
  back, and one that arrived meanwhile is missing. No call can run twice.
  - *Before:* yes.
  - *Start in:* `respondMcpApproval` in `mcp/store.ts`.
  - *Fix:* read the waiting calls again after a refusal, instead of putting the old cards back. (A9)

- **Turning memory off elsewhere closes an open note.** What you were typing in it is lost.
  - *Start in:* `memory/MemoryPage.tsx`.
  - *Fix:* keep the editor open while it holds unsaved text.
- **A follow-up you are typing can disappear.** Another device restarts the same finished subagent first.
  - *Start in:* `subagents/SubagentsPanel.tsx`.
  - *Fix:* keep the text when the box goes away, and offer it again.
- **A page can stay on an old connection.** After a new pairing key for the same computer, an open pull
  request or MCP app stops updating until you open it again.
  - *Start in:* `forge/PullRequestsPage.tsx`.
  - *Fix:* follow the new connection, as the memory page does.

## 3. Features not built yet

- **Share into rein on iPhone.** Needs a share extension, an App Group, provisioning profiles only you
  can make, and the inbox commands on iOS. The interface is ready. [The four steps](../mobile.md#sharing-into-rein).
- **MCP services that do not let apps register themselves.** Today you create a token in the service.
  Needs a field for a client id you registered by hand, or a public document about rein that
  rein-connect would host. The MCP standard now prefers the document.
- **Sign-out that tells the MCP service.** rein deletes its tokens, but the service is not told. Needs
  one more request at sign-out.
- **Workflow steps that wait for their helpers.** A step that starts subagents ends with its own first
  turn and passes on an early answer. Needs the waiting that subagents already have.
- **Keep Windows awake for agents in WSL.** Needs a helper on the Windows side.
- **A quick recovery after a network change on Windows.** Elsewhere rein ends an idle agent whose
  connection died after a VPN change or a sleep. Windows needs its own way to notice.
- **Tell a device that its terminal was closed on another one.** Its tab looks alive until you use it.
  Needs a new event from the daemon.
- **Open a Mermaid diagram in the image viewer.** Needs the viewer to accept a picture made in the app.
- **Ignore a webhook that is sent twice.** Needs rein to remember recent delivery ids per task.
- **Share into an existing thread on Android.** A share always goes to a new thread's draft. Left out
  until somebody asks.

## 4. Flaky or missing tests

**Flaky**

- `a_refresh_that_times_out_or_dies_still_reads_through_the_copy`
  (`crates/rein-daemon/src/worktrees/git/index_refresh.rs`) failed once on a busy machine. The cause is
  not known. Neither pull request touched the file.
- `a_merged_unrelated_history_never_moves_the_key` (`crates/rein-memory/src/project.rs`) still depends on
  luck. It fails about once in 5,000 runs, where it was once in 65, and an unlucky run is slow. Fix: make
  two histories first and use the one that sorts higher as the main one.

**Missing**

- The limit on subagents per thread (ADR-273) has no test for a new subagent on another computer at the limit,
  for a start whose caller goes away, or for the words the agent reads.
- The last fixes to live updates (#388) were merged without running the tests, and have none of their own: a
  subagent update before its list is read, switching computers on the Skills page, a note that changes or is
  deleted while you edit it, the same repository path on two forges, and a reconnect that is cut off.
- The daemon's worktree tests do not run on Windows in CI.
- The iOS push tests (`apps/mobile/native/ios/Tests/ReinPushTests`) are not run by any workflow.
- `scripts/test-forges.sh`, which tests against a real Gitea, does not run in CI. The report on the pull
  request changes says it was not run for them.
- No test covers a rewind that cannot be set aside, although the guide promises that the checkout then stops.
- **Reclaim space** was never timed on a real, large thread history.

## 5. Decided, please do not reopen by accident

- **A snoozed thread that a restart cut off still sends a "failed" phone alert.** It waits for you to
  press **Continue**, so it is not the same as a finished turn, which stays quiet.
- **`⌘F` in a browser tab always opens rein's find**, also on a page with its own. rein has to take the
  key before the page sees it, so "the page first" is not possible.
  ([ADR-271](../decisions.md#adr-271-adding-a-computer-suggests-the-hosts-of-the-ssh-config-and-a-browser-tab-can-find-text-on-its-page))
- **The Android app trusts certificate authorities the person installed.** You approved this, so that a
  self-hosted relay with a private certificate works. The cost: whoever controls such an authority and the
  phone's network, such as an employer, can read what the app exchanges with the relay, sign-in included.
  Agent sessions keep their own encryption.
  ([ADR-270](../decisions.md#adr-270-android-shares-land-in-a-draft-through-a-private-inbox-and-the-app-trusts-cas-the-person-installed))
- **One draft in two windows: the later edit wins.** An open box does not follow the other window. What
  rein does by itself never replaces a draft that another window changed. (ADR-270)
