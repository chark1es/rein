# Kiro and fx

rein runs [Kiro's CLI](https://kiro.dev/docs/cli/) and [fx](https://fx.sh) through the ACP server each
one ships. Both follow the shared behaviour in [acp.md](../acp.md). This page is what rein does
differently for them. Launch commands, installing and permission ids are in
[provider-catalog.md](../provider-catalog.md).

An agent gets this treatment by what it runs (`kiro-cli`, `fx`, or Kiro from the ACP registry), so one
you configured by hand has it too. Other ACP agents aren't affected.

The code is `crates/rein-harness/src/acp/kiro.rs` and `fx.rs` (reading each agent's frames),
`vendor.rs` (models and steering) and `session/vendor_events.rs` (events).

## Kiro

rein asks for Kiro's V3 engine. The behaviour below needs it, except the permission cards.

### Models and effort

- A new Kiro session doesn't list its models. It lists them after one is selected, a moment after it
  confirms the selection. rein selects `auto` (Kiro's documented default) to get the list, checks the
  thread's model against it, and then selects that model. **Check** does the same, so the picker has
  Kiro's models.
- A model Kiro doesn't list is refused with the list. Kiro itself accepts any id and fails at the next
  message.
- Reasoning levels belong to the model. After a change rein waits up to two seconds for Kiro to announce
  the new model before it checks the level.
- With `default`, rein selects nothing and Kiro uses its own default. If Kiro hasn't listed models yet,
  choosing a named model takes effect when the next session starts. A reasoning level needs a named model.

### Permission levels

| rein | Kiro | What happens |
|---|---|---|
| Approval required | autopilot off | Kiro asks before it changes files or runs commands, and again to keep the changes before the turn ends. |
| Full access | autopilot on | Kiro still asks for some edits and commands. rein allows each one, once. |

- rein never picks one of Kiro's lasting choices for you. If a request in Full access has no one-time
  choice, you get the card.
- Kiro's **Always allow** and **Always deny** save a rule for the whole workspace or wider, which would
  outlive the thread. rein shows them only when Kiro offers no one-time choice.
- A card names the command or file. Kiro's own title is only "Write File".

### During a turn

- **Messages sent while Kiro works** join the turn at its next step. The message counts as delivered
  when Kiro says it read it. If the turn ends first, it goes back to the front of the queue. A
  message with an image or file waits for the turn to end.
- **Stop** waits until Kiro has started the prompt, for at most two seconds after it was sent. Kiro can
  lose a cancel that arrives sooner, and finish the turn.
- **Sub-agents** are listed in the Subagents tab with their task, number of tool calls and result. Kiro
  sends their text in the thread's own session; rein keeps it out of the reply. Files they change count
  as the thread's.
- **`/compact`** uses Kiro's compaction request, because Kiro answers a `/compact` message as chat. Kiro
  takes no focus, so text after `/compact` is ignored. Kiro's automatic compactions are recorded too.
- **Your Kiro hooks run.** Kiro turns them off for a client that doesn't ask for them. Kiro runs them,
  not rein.
- A call Kiro makes to fetch its own cloud configuration isn't shown, nor is the `[STEERING …]` note it
  adds to a reply after it reads a message.

## fx

### Providers and models

fx runs models from several providers: Vercel AI Gateway, Codex, Grok, Google and your own connections.
Each has its own list.

- **Check** lists the models of every provider you are signed in to. A provider that is signed out or
  slow is left out; the whole step takes at most 15 seconds.
- Gateway models keep their id (`anthropic/claude-opus-5.5`). Others start with the provider:
  `codex:gpt-5.6-sol`.
- Choosing a model of another provider switches the provider for that session. It doesn't change your
  `fx provider` default. If the model can't be selected, rein switches back. Model and reasoning changes
  made during a turn take effect on the next turn.
- An id without a provider, such as one saved by an earlier rein, means the provider the session is on,
  or the gateway if it can only be a gateway id.

### Permission levels

rein starts fx with `--permission-mode ask` or `full-access`. fx applies the flag to that process only; a
mode changed inside a session would become your default for every later fx run. So a new level
starts with the next message. fx's reviewed `auto` mode isn't offered.

### During a turn

- **MCP servers from `~/.fx/mcp.json`** are started, as in a terminal. fx leaves them out unless the
  client asks.
- **Messages sent while fx works** join the turn, from fx versions that announce steering. The rules are
  the same as for Kiro, with a limit of 64 KiB. Older versions stop the turn and start the next one.
- **Stop with subagents** also closes the session and opens it again. fx's cancel ends the wait for its
  subagents while they can keep working across turns. Rein checks the provider, model, reasoning effort
  and permission mode on resume. If fx can't restore them or reopen the session, Rein ends the process,
  says so, and the next message continues the session.
- **Subagents** are listed in the Subagents tab with their task and answer. fx sends none of their steps
  and cuts long answers short, which rein marks with `…`.
- A tool call you refused shows as denied. fx reports it as failed.
- While fx waits to ask its provider again, the turn shows that it is retrying.

## Errors

When Kiro or fx refuses a message, the turn fails with the agent's own text, without rein's prefix or the
process's log lines. That is where they say which login to run. rein offers a retry only when the same
message can work: not when Kiro calls it a client error, and for fx only after an internal failure.

A conversation the agent no longer has continues in a fresh session with the thread's history, as for any
ACP agent.

## What doesn't work

- **Kiro's agents (personas).** rein has no control for them. A session uses your Kiro default.
- **Forking natively.** Kiro can copy a conversation up to a message, but rein decides this per harness,
  not per agent. A fork starts from the thread's history.
- **Kiro's context meter.** Kiro reports a percentage; rein's meter needs token counts.
- **Kiro's reasoning levels before a session exists.** They differ by model, and a check stores one list
  for the agent. They appear once the session runs a named model.
- **Kiro's own compaction summary** isn't kept with the compaction record.
- **fx's fast modes** aren't offered.
- **Permission requests from fx's subagents.** fx doesn't forward them, so in Approval required a
  subagent that needs one can't go on.
- **Usage limits** are recognised only when the agent sends ACP’s quota code `-32003`.
  Automatic resume also needs a valid future reset time and an enabled resume policy.
- **fx on Windows.** There is no build.

## Sources

- [Kiro's ACP page](https://kiro.dev/docs/cli/acp/) and
  [V3 migration guide](https://kiro.dev/docs/cli/v3/acp-migration/): methods, option ids, update kinds
  and permission fields.
- [fx's ACP page](https://fx.sh/docs/using-fx/acp) and
  [source at v0.0.21](https://github.com/vercel-labs/fx/tree/v0.0.21/src/acp): launch flags, options,
  steering, retry notices and errors.
- T3 Code's `provider-kiro` and `provider-fx` packages and their recorded sessions, at
  [60d560c7](https://github.com/pingdotgg/t3code/tree/60d560c7794ecb3b98e47d08d018cd7b78c96979/packages)
  (Kiro CLI 2.32, fx 0.0.13 to 0.0.16).

These come only from T3 Code, not from vendor documentation: Kiro's `autopilot` option, its hooks setting,
the steering reply, sub-agent frames, the cloud configuration call and the lost early cancel, and that
fx's subagents outlive a cancel.

fx's page says a message that misses its turn is refused. Version 0.0.21 runs it as the next prompt
instead. rein handles both.

rein's code has not been run against either agent. The tests replay the recorded shapes.
