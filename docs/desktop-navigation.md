# Desktop navigation

Three ways to get around conversations: give one its own window, move through a long one, and open a
new one from a link.

## A conversation in its own window

In the desktop app, open a thread's **...** menu in its header and choose **Open in new window**.
Choosing it again for the same thread brings its window forward.

- The window shows that thread with its composer, terminal, IDE view and right panel. It has no
  sidebar, and it keeps the system's own title bar, named after the thread.
- It connects by itself. Closing it stops nothing, and the thread keeps running. It keeps working
  while the main window is hidden or in the tray. Quitting rein closes every window.
- A thread on another computer opens once that computer is connected. Until then the window says it is
  waiting.
- The window stays on its conversation. Settling it does not move on to the next thread, the next and
  previous thread shortcuts do nothing, and new threads start in the main window: **New thread** only
  says so. **IDE** opens this thread's IDE view.
- If you leave the conversation, for example by opening Settings, **Show the conversation** brings it
  back. A search result you choose still opens in the window.
- Windows are not opened again after a restart, and their size is not remembered.

The main window keeps everything the app does once: notifications, sign-in and other links, updates,
window capture, and the Browser tab. Dev server previews that need a port forward to another computer
also open only there. The menu item is not in a browser tab, where a new tab does the same, or on the
phone.

### What the window may do

`apps/desktop/src-tauri/src/conversation_windows.rs` opens the window on the app's own page, at the
address the main window started with plus `conversation=<thread>@@<computer>`.

- The shell labels it `conversation-<hash>`. The page knows what it is by that label, which only the
  shell can set, never by its address.
- `main_view::only_main` still answers the main window alone. A conversation window may run only the
  commands listed in `conversation_windows::COMMANDS`: the keychain, connecting to computers, previews
  and links. Browser tabs, port forwards, updates, capture, settings and opening another conversation's
  window are refused.
- `capabilities/conversation.json` grants events, its own window's state and web links.
- `navigation_guard` holds it to the app's origin. A foreign page that still loads closes the window.
- The page listens for shell events under its own label, because a listener for any target would also
  hear the main window's sign-in callbacks and notification taps.
- `bootWatchers.ts` starts only the watchers its view needs, so nothing is notified or answered twice.

If the page's process crashes, macOS reloads it. On Windows and Linux, close the window and open it
again; only the main window recovers by itself there.

## Moving through a long thread

A thread with five or more turns shows a timeline in the gutter beside the conversation.

- **Minimap:** one line per turn. The turn you are reading is longer and coloured. Point at a line to
  read the start of the message that began it, and click to go there. With more turns than fit, a line
  stands for a few neighbours. A very short window shows only the buttons.
- **Previous turn** and **Next turn** start from the turn on screen. Partway through a turn, Previous
  goes to its start first. At the first loaded turn, the button becomes **Load earlier turns** when
  the thread has more.
- **Keyboard:** the shortcuts are unchanged (`turn.previous` and `turn.next`, Cmd/Ctrl+[ and ] unless
  you rebound them). Tab reaches the minimap as one stop; the up and down arrows move between its
  lines and Enter goes to one.
- **Phone:** the two buttons, without the minimap, while you are away from the end.

The minimap covers the turns that are loaded. Going to a turn stops the thread following its newest
output, like scrolling up does; **Jump to latest** follows again.

The code is `apps/ui/src/features/timeline`. `timeline.ts` decides what to mark and where a step goes,
and `ThreadStream` does the scrolling.

## Prompt links

A prompt link fills in a new thread. Write a prompt in a new thread on a computer and choose **Copy
prompt link**, or write one by hand:

```text
rein://new-thread?prompt=Fix%20the%20flaky%20test&repo=acme/api&harness=claude-code&model=<model id>
```

| Parameter | Meaning |
| --- | --- |
| `prompt` | Required. Up to 8,000 characters. |
| `repo` | `repo`, `owner/repo` or `host/owner/repo`, or its web address. |
| `harness` | `claude-code`, `codex`, `opencode` or `antigravity`. Your own ACP agents cannot be named. |
| `model` | A model id as the harness lists it. |

Percent-encode each value. The hosted web app copies a link to itself instead,
`https://<your relay>/app/#new-thread?...`, which works in any browser. The words come after the `#`, so
the browser never sends them to the server.

Copying includes the text, the repository (or the project's name when it has no remote), the harness,
and the model if you picked one. It never includes a folder path, a computer, files or references. The
link is not a secret store: anyone who has it can read the prompt.

This is not a [guest link](guest-links.md), which lets someone follow a thread of yours.

### Opening one

Anyone can write a link, so opening one only shows a review:

1. rein shows the whole prompt, the repository and the model. It removes characters that cannot be
   seen, such as text direction overrides, and says that it did.
2. It suggests your project for that repository. A project with another owner's repository of the same
   name is never suggested. If none fits, or several do, you choose, or choose **No project**.
3. **Open draft** opens a new thread with the prompt in it. If that draft already had text, the prompt
   goes below it. The harness and model are chosen only if this computer offers them; otherwise the
   draft keeps its own and rein says so. While the harness's model list is still being read, rein waits
   for it for up to 55 seconds. A model you pick meanwhile stays.
4. You press **Start** when you are ready.

A link never sends a prompt, starts a thread, adds or clones a project, checks out a branch or changes
a permission mode. A link that repeats a value, or names a repository or model that is not one, is
refused whole. Several links are shown one after another, at most five waiting.

Links that arrive before the page is ready wait in the shell (`src/prompt_links.rs`), so a link can
start the app. They are kept in memory only. In the hosted web app, open the link again if you had to
sign in first.

The code is `apps/ui/src/features/promptLinks`: `promptLink.ts` reads and writes links, `offers.ts`
queues them, `PromptLinkReview.tsx` is the review, and `useAcceptedPromptLink.ts` fills in the draft.
