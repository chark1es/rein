# rein documentation

Every page in this folder, by what you want to do. Each page describes what the code does
today; if one disagrees with the app, the page is wrong. Building and running rein from source is
in the [root README](../README.md).

## Product and design

- [PRODUCT.md](../PRODUCT.md): who rein is for, what it promises, and the principles behind it.
- [DESIGN.md](../DESIGN.md): the Quiet native design system: tokens, type, layout, components.
- [ux.md](ux.md): the frame, the thread lifecycle (Pinned, Active, Working, Snoozed, Settled), the
  keyboard map, and the rules for states, errors and wording.
- [appearance.md](appearance.md): themes, your own theme, custom CSS and safe mode, and a colour
  per computer.
- [PRIVACY.md](../PRIVACY.md): the privacy policy (the website's `/privacy/` renders it).
- [design/brand](../design/brand/README.md): the logo and app icon sources.

## Getting started and self-hosting

- [self-hosting.md](self-hosting.md): run the `rein-connect` relay yourself: compose, OIDC
  providers, every setting, upgrading an h4rn deployment.
- [managed-deployments.md](managed-deployments.md): an administrator's file with default and locked
  settings, allowed agents and the update policy for a computer.
- [release.md](release.md): what a release ships, how a tag becomes one, update signing, the
  secrets it needs, and rollback.

## Using rein

- [Drive rein from a terminal](cli-control.md) covers threads, projects, usage, themes and diagnostics.

- [computers.md](computers.md): every computer on your account connected at once, one inbox,
  each computer's state, asleep laptops, adding a computer over SSH, and removing a computer on
  this device.
- [wsl.md](wsl.md): WSL on Windows: one-click headless install in every WSL distribution, per-distro
  ports, Use WSL only mode, fallback notice, and Windows-to-WSL path translation.
- [terminal.md](terminal.md): terminals on any computer: how input, the shell's environment,
  startup and exit work, and what each platform starts.
- [load-warnings.md](load-warnings.md): the notice when a computer runs low on memory or disk
  space or is overloaded, stopping the agents using the most, hiding it, and OOM protection.
- [welcome.md](welcome.md): the Welcome page (install and sign in to agents, get the phone app,
  import projects), `reind up` for a headless computer, and new-device alerts and approval.
- [desktop-navigation.md](desktop-navigation.md): a conversation in its own desktop window, the
  minimap and turn buttons of a long thread, and links that fill in a new thread's prompt.
- [composer.md](composer.md): the reply box: drafts, model and permission controls, `@` files,
  `/` commands, the queue and the offline outbox.
- [worktrees.md](worktrees.md): start a thread in its own git checkout, from origin or a local
  branch.
- [project-folders.md](project-folders.md): several repositories and folders as one project, what
  agents may do in each, and choosing them for a worktree thread.
- [project-config.md](project-config.md): `rein.json`: project actions, worktree defaults and an
  icon checked into the repository, and approving its commands per computer.
- [diffs.md](diffs.md): the IDE's four diff sources (Uncommitted, Turn, Branch, Commits) and line
  comments.
- [git-actions.md](git-actions.md): the git button: commit, push and open a pull request in one
  click.
- [fork.md](fork.md): start a new thread from a finished point in another one.
- [thread-extras.md](thread-extras.md): regenerate a title, move a thread to another project, side
  chats, tool-call modes and what a thread row shows.
- [thread-groups.md](thread-groups.md): keep threads with a shared goal together in the sidebar,
  across projects and computers (Labs).
- [rewind.md](rewind.md): edit an earlier prompt and rewind the thread (and optionally the files).
- [provider-switch.md](provider-switch.md): move a thread to another harness between turns.
- [compaction.md](compaction.md): compaction records, the checkpoint rein keeps of what a
  compaction loses, and Compact now.
- [models.md](models.md): where model lists come from and why rein never names a model itself.
- [opencode.md](opencode.md): how rein runs OpenCode, catches up after a dropped event stream,
  and decides when an OpenCode turn has ended.
- [import.md](import.md): turn conversations Claude Code and Codex already saved into threads.
- [thread-move.md](thread-move.md) explains how to continue a thread and its Git work on another computer (Labs).
- [subagents.md](subagents.md): child threads, delegation and the subagent tree.
- [guest-links.md](guest-links.md): let one teammate follow one thread in a browser.
- [scheduled-tasks.md](scheduled-tasks.md): run prompts on a schedule or from a webhook.
- [workflows.md](workflows.md): multi-step runs from TOML files, resumed after a restart (Labs, off by default).
- [text-generation.md](text-generation.md): thread titles written by a model.
- [voice.md](voice.md): dictate into the composer, in the browser or transcribed on the host, with
  your own spellings and an optional cleanup model, and have replies read aloud.
- [local-speech.md](local-speech.md): speech models the host downloads and runs itself.
- [window-capture.md](window-capture.md): capture another app's window (and its app text) into
  your draft from the desktop app, the shortcut, and each platform's permissions.
- [html-preview.md](html-preview.md): the sandboxed Preview tab for HTML an agent wrote.
- [dev-servers.md](dev-servers.md): the Servers list in the Preview tab, opening a thread's dev
  server on any device through the preview tunnel, and the setting that turns it off.
- [browser.md](browser.md): the Browser tab in the desktop app, and a browser hosted by the computer itself: tabs, viewports, the element
  picker, drawing on a screenshot, [profile preferences](browser.md#a-profiles-preferences-file)
  and agents using a tab (Labs).
- [devices.md](devices.md): the Device tab (Labs): watch and drive a computer's Android emulators,
  phones and iOS Simulators beside a thread, what to install, and the agents' device tools.
- [thread-media.md](thread-media.md): images an agent shows in a thread, the image viewer, and
  file references that open in rein.
- [notifications.md](notifications.md): desktop and browser notifications, and when they stay
  quiet.
- [instructions.md](instructions.md): your own instructions for every harness, for all projects
  and per project, and what each harness receives.
- [memory.md](memory.md): cross-harness memory (Labs, off by default).

## Phone and connectivity

- [mobile.md](mobile.md): the Android and iOS app: how it starts, pairing, demo mode, and building
  and running it.
- [mobile-notifications.md](mobile-notifications.md): phone alerts through Connect, Android
  Live Updates, and the iPhone's widget and Live Activity.
- [mobile-ota.md](mobile-ota.md): interface updates over the air for the phone app: what can ship
  without a store build, the fingerprint, publishing and rollback.
- [transport.md](transport.md): the end-to-end encrypted, multipath connection between a device
  and a daemon, and what the relay can see.
- [sync-vault.md](sync-vault.md): the end-to-end-encrypted vault that memory, projects and
  instructions sync over: the account vault key, how it reaches each computer, and the relay.

## Integrations

- [forges.md](forges.md): pull requests and issues on GitHub, GitLab, Gitea, Forgejo, Bitbucket
  Cloud and Azure DevOps.
- [additional-forges.md](additional-forges.md): Bitbucket Data Center, GitCafe, Cursor Origin and
  the TanStack Source beta: how each connects, and what rein does not do there.
- [mcp.md](mcp.md) covers the MCP hub, sharing servers across machines and
  [setting up a review council](mcp.md#council-review).
- [skills.md](skills.md): the skill registry and how each harness receives skills.
- [cliproxyapi.md](cliproxyapi.md): putting CLIProxyAPI in front of harnesses.
- [acp.md](acp.md): running any Agent Client Protocol command as a harness.
- [Provider catalog](provider-catalog.md) covers setup, Pi and the public ACP registry.
  - [Copilot](providers/copilot.md), [Cursor](providers/cursor.md) and [Muse Code](providers/muse.md)
    explain how to sign in to each SDK and which permission levels it supports.
  - [Kiro and fx](providers/kiro-fx.md) covers model selection, steering and subagents over ACP.
- [secrets.md](secrets.md): 1Password `op://` references in MCP and agent settings, and private
  secret cards agents open in a thread.
- [outside-agents.md](outside-agents.md): tools for agents rein runs, and OAuth access for agents
  it did not start.
- [research/cliproxyapi.md](research/cliproxyapi.md) and
  [research/orbitid.md](research/orbitid.md): the source studies the CLIProxyAPI and OrbitID
  integrations were built on.
- [T3 Code review, 26 December 2026](research/t3code-2026-12-26.md) ranks the changes to rein
  and links the ledger of all 23,585 merged pull requests in the snapshot.
- [T3 Code performance review, 30 December 2026](research/t3code-2026-12-30.md): what rein took over to
  feel as fast, the state of each of the 514 pull requests that apply, and what is open.
- [research/t3code-whats-left.md](research/t3code-whats-left.md): what is left to do after the t3code
  comparison: the release, known bugs that can wait, features not built, and tests.

## Internals

- [metering.md](metering.md): the usage ledger, account limits and automatic resume after a rate
  limit.
- [i18n.md](i18n.md): how strings are translated (en, zh-CN, es, ja) and the guard tests.
- [telemetry.md](telemetry.md): send a computer's traces, metrics and logs to your own OpenTelemetry
  collector (off by default), and what is never included.
- [performance.md](performance.md): the performance budgets CI checks (thread fold, streaming
  render, startup bundle) and how the app stays fast.
- [upstream-ui-sdk.md](upstream-ui-sdk.md): UI SDK bugs rein works around, and when to remove the
  workarounds.

## Decisions

- [decisions.md](decisions.md): every architecture decision record (ADR-001 onward). A replaced
  ADR stays, and its status names the one that replaced it.

## Keeping docs tidy

- `node scripts/check-doc-links.mjs` fails on a relative Markdown link to a missing file or heading;
  CI runs it when Markdown changes.
- Feature pages keep their paths (`docs/<name>.md`), because code comments and other pages link to
  them. Add a new page to this index.
- Point-in-time material (review rounds, audits, screenshots) belongs in the pull request that used
  it, not in this folder.
