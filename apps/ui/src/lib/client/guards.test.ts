import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ClientFrame, ClientRequest, ResponseBody } from "@/gen";
import { neverDispatched, outcomeUnknown, ReinClient } from "./client";
import { clientSource, toProtoError } from "./errors";
import { GUARDS, knowsRepeat, type Offers, REPEAT_IDS, unknownGuard } from "./guards";
import { isSameComputer } from "./reached";
import type { Transport, TransportHandlers } from "./types";

/**
 * What goes to a daemon that is not the one a request was made for (ADR-321, ADR-325):
 * nothing to another computer, and nothing that depends on a field it does not read.
 */

/** Every hello flag that a guard needs, and so a daemon that knows them all. */
const NEWEST: Offers = {
  thread_lifecycle: 7,
  client_message_ids: true,
  side_chat_start_ids: true,
  queue_message_revisions: true,
  schedule_revision: true,
  schedule_filters: true,
  issue_create_expectations: true,
  project_override_fields: true,
  ungroup_members: true,
  usage_hidden_models: true,
  usage_model_merges: true,
  pinned_writes: true,
  guarded_revert: true,
  guarded_delete: true,
  project_config: true,
  thread_extras: true,
  thread_groups: true,
  thread_search: true,
};
/** The same computer, gone back to a build that knows what it is asked and no guard. */
const OLDER: Offers = {
  thread_lifecycle: 4,
  usage_hidden_models: true,
  project_config: true,
  thread_extras: true,
  thread_groups: true,
  thread_search: true,
};

class Socket implements Transport {
  readonly kind = "mock" as const;
  readonly asked: ClientRequest[] = [];
  private handlers: TransportHandlers | null = null;

  constructor(
    private readonly hello: Offers,
    private readonly answers = true,
    /** The end of its history, as its subscribe says it; null for no answer. */
    private readonly head: number | null = 0,
  ) {}

  connect(handlers: TransportHandlers): void {
    this.handlers = handlers;
    handlers.onOpen();
  }

  send(data: string | ArrayBuffer | Uint8Array): void {
    if (typeof data !== "string") return;
    const { id, body } = JSON.parse(data) as ClientFrame;
    const reply = (answer: unknown) =>
      this.handlers?.onMessage(
        JSON.stringify({ kind: "response", id, result: { Ok: answer as ResponseBody } }),
      );
    if (body.type === "hello") {
      reply({
        type: "hello",
        protocol_version: 1,
        server_version: "test",
        device_id: "dev_test",
        daemon_machine_id: null,
        local_host: "host_a",
        hosts: [],
        daemon_timezone: "UTC",
        ...this.hello,
      });
    } else if (body.type === "subscribe") {
      if (this.head !== null) reply({ type: "subscribed", replay_through: this.head });
    } else {
      this.asked.push(body.type === "once" ? body.request : body);
      if (this.answers) reply({ type: "ack" });
    }
  }

  close(): void {}

  drop(): void {
    this.handlers?.onClose({ code: 1006, reason: "", wasClean: false });
  }
}

/** A client whose sockets are `sockets`, in that order. */
function through(...sockets: Socket[]) {
  let next = 0;
  const client = new ReinClient({
    transportFactory: () => sockets[Math.min(next++, sockets.length - 1)] as Socket,
    reconnect: { baseMs: 5, jitter: 0, maxAttempts: 4 },
    transportLabel: "mock",
  });
  client.start();
  return client;
}

const pass = (ms = 1) => vi.advanceTimersByTimeAsync(ms);
const caught = (work: Promise<unknown>) => work.then(() => null).catch((error: unknown) => error);
const at = (journal_id: string, more: Offers = {}): Offers => ({ ...NEWEST, journal_id, ...more });
const ask = (body: object) => body as Parameters<ReinClient["request"]>[0];
const search = ask({ type: "search_threads", query: "secret plans", limit: 1 });
const message = ask({ type: "send_message", thread_id: "t", text: "x", client_message_id: "c1" });

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

describe("a request belongs to the computer it was made for", () => {
  it.each([
    ["a read that is sent again", search],
    ["a message with an id", message],
    [
      "a side question",
      ask({ type: "start_side_chat", thread_id: "t", question: "?", start_id: "s" }),
    ],
    ["an archive", ask({ type: "archive_thread", thread_id: "t" })],
  ])("%s goes to no other one, before or after it was written", async (_, body) => {
    const first = new Socket(at("jrn_a", { idempotent_actions: true }), false);
    const second = new Socket(at("jrn_b", { idempotent_actions: true }));
    const client = through(first, second);
    await pass();
    const cut = caught(client.request(body));
    await pass();
    expect(first.asked).toHaveLength(1);
    first.drop();
    const waiting = caught(client.request(body));
    await pass(20);

    expect(client.computer).toBe(2);
    expect(second.asked).toEqual([]);
    // The first may have it; the other never left.
    expect([outcomeUnknown(await cut), neverDispatched(await cut)]).toEqual([true, false]);
    expect(neverDispatched(await waiting)).toBe(true);
    // One that is made there goes there.
    await client.request(body);
    expect(second.asked).toHaveLength(1);
    client.stop();
  });

  it("goes on with a daemon that was started again or updated, and one that comes back", async () => {
    const first = new Socket(at("jrn_a", { daemon_boot_id: "one" }), false);
    const again = new Socket(at("jrn_a", { daemon_boot_id: "two", daemon_machine_id: "m_1" }));
    const client = through(first, again);
    await pass();
    const cut = client.request(search);
    await pass();
    first.drop();
    const waiting = client.request(message);
    await pass(20);
    await expect(cut).resolves.toEqual({ type: "ack" });
    await expect(waiting).resolves.toEqual({ type: "ack" });
    expect(client.computer).toBe(1);
    client.stop();
  });

  it("made before the first hello, is for whoever answers that, and then for no other", async () => {
    const first = new Socket(at("jrn_a"), false);
    const second = new Socket(at("jrn_b"));
    const client = through(first, second);
    expect(client.computer).toBe(0);
    const early = caught(client.request(search));
    await pass();
    expect(first.asked).toHaveLength(1);
    first.drop();
    await pass(20);
    expect(outcomeUnknown(await early)).toBe(true);
    expect(second.asked).toEqual([]);
    client.stop();
  });

  it("keeps the later steps of work begun with one computer from another", async () => {
    const first = new Socket(at("jrn_a"));
    const second = new Socket(at("jrn_b"));
    const client = through(first, second);
    await pass();
    const { computer } = client;
    await client.request(search, { computer });
    first.drop();
    await pass(20);
    expect(neverDispatched(await caught(client.request(search, { computer })))).toBe(true);
    expect(second.asked).toEqual([]);
    client.stop();
  });

  const run = (daemon_boot_id: string) => at("jrn_a", { daemon_boot_id });
  it.each<[string, boolean, [Offers, number], [Offers, number | null]]>([
    ["the same run", true, [run("one"), 90], [run("one"), 90]],
    // It can stand on a backup from the very place this client had read to.
    ["another run, though it goes on from the cursor", false, [run("one"), 90], [run("two"), 90]],
    ["one without a name for its run", true, [at("jrn_a"), 90], [at("jrn_a"), 95]],
    ["the same that is behind the cursor", false, [at("jrn_a"), 90], [at("jrn_a"), 40]],
    ["the same that does not say where it is", false, [at("jrn_a"), 90], [at("jrn_a"), null]],
    ["an older one that names no journal either", false, [NEWEST, 90], [NEWEST, 90]],
  ])("of a message: the second copy may go to %s: %s", async (_, mayGo, one, two) => {
    const first = new Socket(one[0], false, one[1]);
    const second = new Socket(two[0], true, two[1]);
    const client = through(first, second);
    await pass();
    const before = client.history;
    const cut = client.request(message).then(
      () => "answered",
      (error: unknown) => (outcomeUnknown(error) ? "unknown" : error),
    );
    const read = client.request(search);
    await pass();
    first.drop();
    // A subscribe that is not answered is waited for so long.
    await pass(6_100);
    expect(await cut).toBe(mayGo ? "answered" : "unknown");
    // Who asks anew goes by the same.
    expect(client.history === before).toBe(mayGo);
    // A read is not harmed by a second time.
    await expect(read).resolves.toEqual({ type: "ack" });
    expect(second.asked.filter((body) => body.type === "send_message")).toHaveLength(mayGo ? 1 : 0);
    client.stop();
  });
});

describe("which hellos are of one computer", () => {
  const a = { machineId: "m_a", journalId: "jrn_a", hostId: "host_a" };
  it.each([
    ["a restart", {}, true],
    ["a sign-out", { machineId: null }, true],
    ["another name for its host", { hostId: "host_b" }, true],
    ["another machine with a copy of the disk", { machineId: "m_b" }, false],
    ["a journal that was replaced", { journalId: "jrn_b" }, false],
    ["an older build of it", { journalId: null, machineId: null }, true],
    ["an older build of another", { journalId: null, machineId: null, hostId: "host_b" }, false],
  ])("%s", (_, change, isSame) => {
    expect(isSameComputer(a, { ...a, ...change })).toBe(isSame);
    expect(isSameComputer({ ...a, ...change }, a)).toBe(isSame);
  });
});

/** A request that carries `field` alone. */
function carrying(type: string, field: string): ClientRequest {
  const value = field.endsWith("webhook_filters") ? [{}] : "x";
  const body = field
    .split(".")
    .reduceRight<unknown>((inner, name) => ({ [name]: inner }), value) as object;
  return { type, ...body } as unknown as ClientRequest;
}
const guards = Object.entries(GUARDS).flatMap(([type, list]) =>
  (list ?? []).map(({ field, kind }) => [type, field, kind] as const),
);

describe("a guard the daemon does not know", () => {
  it.each(guards)("keeps %s with %s from being written", async (type, field, kind) => {
    const body = carrying(type, field);
    const newest = new Socket(NEWEST);
    const older = new Socket(OLDER);
    const client = through(newest, older);
    await pass();
    await client.request(ask(body));
    expect(newest.asked).toEqual([body]);

    // It waits through a reconnect, which reaches the older build.
    newest.drop();
    const waiting = caught(client.request(ask(body)));
    await pass(20);
    const proto = toProtoError(await waiting);
    expect(proto.code).toBe("unsupported");
    expect(clientSource(proto)?.kind).toBe(kind);
    expect(older.asked).toEqual([]);
    client.stop();
  });

  it("asks nothing of a request without one", () => {
    expect(unknownGuard(ask({ type: "queue_message" }), {}, NEWEST)).toBeNull();
    const none = { type: "create_schedule", task: { webhook_filters: [] } };
    expect(unknownGuard(ask(none), {}, NEWEST)).toBeNull();
  });

  it("goes on asking a daemon that never offered to check what it is sent anyway", async () => {
    const older = new Socket(OLDER);
    const client = through(older);
    await pass();
    const push = carrying("git_push", "expect");
    await client.request(ask(push));
    // The other kind is not sent there at all.
    const queue = caught(client.request(ask(carrying("queue_message", "expected_revision"))));
    expect(toProtoError(await queue).code).toBe("unsupported");
    expect(older.asked).toEqual([push]);
    client.stop();
  });

  it.each(Object.entries(REPEAT_IDS))(
    "lets a first %s go without its id being read, and no second one",
    async (type, id) => {
      const body = carrying(type, id?.field ?? "");
      expect([knowsRepeat(body, NEWEST), knowsRepeat(body, OLDER)]).toEqual([true, false]);
      const newest = new Socket(NEWEST, false);
      const older = new Socket(OLDER);
      const client = through(newest, older);
      await pass();
      const cut = caught(client.request(ask(body)));
      await pass();
      newest.drop();
      const first = client.request(ask(body));
      await pass(20);
      expect(outcomeUnknown(await cut)).toBe(true);
      await first;
      expect(older.asked).toHaveLength(1);
      client.stop();
    },
  );
});

/**
 * Optional fields that are no guard: a daemon that ignores one does what it did before
 * the field was there, or could not be sent the request at all.
 */
const NO_GUARD: Record<string, readonly string[]> = {
  "says how much, or how, to answer": [
    "export_damaged_thread.after_seq",
    "search_threads.before_seq",
    "search_threads.limit",
    "get_thread.skip_summaries",
    "get_thread.tail_turns",
    "get_thread.before_seq",
    "terminal_attach.snapshot_parts",
    "fs_list.listing_id",
    "fs_read.max_bytes",
    "fs_find_files.progressive",
    "fs_watch.batch",
    "fs_branches.query",
    "fs_branches.limit",
    "fs_branches.cursor",
    "get_usage.merge_models",
    "git_status.updates",
    "git_push.long_push",
    "forge_open_pr.long_push",
  ],
  "is sent by the client itself, after the hello that offers it": [
    "subscribe.watch_damaged_threads",
    "subscribe.since_boot_id",
    "subscribe.accepts_snapshot",
    "subscribe.thread_ids",
  ],
  "is a choice that an older daemon does without": [
    "create_thread.start_from_origin",
    "create_thread.chat",
    "create_thread.group",
    "compact_thread.focus",
    "force_stop_agent.agent_id",
    "snooze.placement",
    "unsettle_thread.restore_unsettled_at",
    "unsettle_thread.placement",
    "pin_thread.order_key",
    "pin_thread.section_keys",
    "unpin_thread.placement",
    "reorder_pinned_thread.section_keys",
    "reorder_active_thread.section_keys",
    "list_proxy_models.access_key",
    "set_proxy_harness_override.access_key",
    "pick_proxy_failover.access_key",
    "start_connect_sign_in.machine_name",
    "start_connect_sign_in.expected_user_id",
    "generate_pull_request_text.base_remote",
    "forge_hand_pr_to_agent.review_thread_id",
    "list_harness_models.agent_id",
    "list_harness_commands.host",
    "list_harness_commands.agent_id",
    "list_harness_commands.workspace_path",
    "list_harness_commands.thread_id",
    "enhance_prompt.review_guide",
    "start_side_chat.turn_id",
    "set_project_config_trust.worktree_commands",
  ],
  "finds one's own start again, and holds none back": [
    "start_project_clone.submission_id",
    "import_sessions.submission_id",
  ],
  "has a check of its own (`ignoresRecordingGuard`)": [
    "transcribe_audio.local_only",
    "transcribe_audio.speech_epoch",
    "transcribe_audio.path",
  ],
  "sends back what this daemon named, which one that knows none does not": [
    "confirm_pairing.confirmation_id",
    "set_hidden_usage_models.hidden_by",
    "restore_worktree.commit",
    "restore_worktree.use_as_it_is",
    "commit_host_update.stop_terminals",
    "ungroup_threads.joined_before",
  ],
  "came with the request itself, or matters only to a second copy": [
    "set_usage_model_merges.seen_rows",
    "interrupt.turn_id",
    "send_message.turn_id",
  ],
};

describe("every optional field of a request", () => {
  it("is a guard, or says here why it is none", () => {
    const source = readFileSync(new URL("../../gen/ClientRequest.ts", import.meta.url), "utf8");
    const optional: string[] = [];
    let type = "";
    for (const [, named, field] of source.matchAll(/"type": "([a-z_]+)"|^([a-z_0-9]+)\?: /gm)) {
      if (named) type = named;
      else optional.push(`${type}.${field}`);
    }
    expect(optional.length).toBeGreaterThan(50);
    const known = new Set([
      ...Object.values(NO_GUARD).flat(),
      ...guards.map(([request, field]) => `${request}.${field}`),
      ...Object.entries(REPEAT_IDS).map(([request, id]) => `${request}.${id?.field}`),
    ]);
    // A new one belongs into `GUARDS` when a request without it does something else than
    // the person was shown.
    expect(optional.filter((field) => !known.has(field))).toEqual([]);
  });
});
