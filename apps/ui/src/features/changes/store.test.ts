import { describe, expect, test, vi } from "vitest";

import type { ClientRequest, FsDiff, FsTurnFile, ResponseBody, ThreadSummary } from "@/gen";
import { ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";

import {
  againstFor,
  DIFF_PLACE_MS,
  type DiffQueue,
  latestTurn,
  loadDiffsBounded,
  loadTurnChanges,
  revertBlock,
  revertDeletes,
  revertFile,
  revertFiles,
  totalLines,
} from "./store";

await ensureNamespaces(["thread"]);

const thread = {
  thread_id: "thr_1",
  host: "atlas",
  workspace_path: "/home/you/code/api",
  title: "Fix the test",
  harness: "claude_code",
  model: "claude-sonnet-5-5",
} as ThreadSummary;

const file: FsTurnFile = {
  path: "tests/setup.ts",
  added: 4,
  removed: 1,
  before_etag: "before",
  baseline: "present",
  after_etag: "after",
};

const modified: FsDiff = {
  path: "tests/setup.ts",
  against: { kind: "head" },
  label: "HEAD",
  before: "old\n",
  after: "new\n",
  binary: false,
  too_large: false,
  note: null,
};

describe("touch counting", () => {
  test("sums added and removed across files", () => {
    expect(totalLines([file, { ...file, path: "b", added: 2, removed: 3 }])).toEqual({
      added: 6,
      removed: 4,
    });
  });

  test("an empty change set is zero", () => {
    expect(totalLines([])).toEqual({ added: 0, removed: 0 });
  });
});

describe("turn selection", () => {
  test("defaults to the latest turn", () => {
    expect(
      latestTurn([
        { id: "a", label: "Turn 1" },
        { id: "b", label: "Turn 2" },
      ]),
    ).toBe("b");
  });

  test("has no selection when there are no turns", () => {
    expect(latestTurn([])).toBeNull();
  });
});

describe("comparison scope", () => {
  test("turns into the daemon's DiffAgainst shape", () => {
    expect(againstFor("head", thread, "turn_1")).toEqual({ kind: "head" });
    expect(againstFor("agent", thread, "turn_1")).toEqual({
      kind: "agent_turn",
      thread_id: "thr_1",
      turn_id: "turn_1",
    });
  });
});

describe("loadTurnChanges", () => {
  test("names the thread and turn", async () => {
    const seen: ClientRequest[] = [];
    const response: ResponseBody = {
      type: "fs_turn_changes",
      changes: {
        thread_id: "thr_1",
        turn_id: "turn_1",
        files: [file],
        complete: false,
        note: null,
      },
    };
    const changes = await loadTurnChanges(
      async (request) => {
        seen.push(request);
        return response;
      },
      thread,
      "turn_1",
    );
    expect(changes.files).toHaveLength(1);
    expect(seen[0]).toMatchObject({
      type: "fs_turn_changes",
      thread_id: "thr_1",
      turn_id: "turn_1",
      workspace: "/home/you/code/api",
    });
  });

  test("rejects a mismatched response", async () => {
    await expect(loadTurnChanges(async () => ({ type: "ack" }), thread, "turn_1")).rejects.toThrow(
      "did not return a change set",
    );
  });
});

const turnDiff: FsDiff = {
  ...modified,
  against: { kind: "agent_turn", thread_id: "thr_1", turn_id: "turn_2" },
  label: "Turn 2",
};

const written = (path: string): ResponseBody => ({
  type: "fs_written",
  result: { path, etag: "new", size_bytes: 4, modified_at: null, conflict: null },
});

describe("revertFile", () => {
  test("writes the pre-turn bytes with the listed etag as the base", async () => {
    const seen: ClientRequest[] = [];
    const result = await revertFile(
      async (request) => {
        seen.push(request);
        return written("tests/setup.ts");
      },
      thread,
      "turn_2",
      file,
      turnDiff,
    );
    expect(result.outcome).toBe("reverted");
    expect(seen).toHaveLength(1);
    expect(seen[0]).toMatchObject({
      type: "fs_write",
      revert: turnDiff.against,
      path: "tests/setup.ts",
      content: "old\n",
      base_etag: "after",
    });
  });

  test("with the vs HEAD view shown, reverts to the turn's snapshot, not HEAD", async () => {
    // Turn 1 created foo.ts (never committed); turn 2 edited it. HEAD has no
    // foo.ts, so a HEAD-based revert deleted turn 1's work too.
    const foo: FsTurnFile = {
      path: "foo.ts",
      added: 1,
      removed: 0,
      before_etag: "after-turn-1",
      baseline: "present",
      after_etag: "after-turn-2",
    };
    const headView: FsDiff = {
      ...modified,
      path: "foo.ts",
      against: { kind: "head" },
      before: null,
      after: "turn 1\nturn 2\n",
    };
    const seen: ClientRequest[] = [];
    const result = await revertFile(
      async (request) => {
        seen.push(request);
        if (request.type === "fs_diff") {
          return {
            type: "fs_diff",
            diff: { ...turnDiff, path: "foo.ts", before: "turn 1\n", after: "turn 1\nturn 2\n" },
          };
        }
        return written("foo.ts");
      },
      thread,
      "turn_2",
      foo,
      headView,
    );
    expect(result.outcome).toBe("reverted");
    expect(seen.map((request) => request.type)).toEqual(["fs_diff", "fs_write"]);
    expect(seen[0]).toMatchObject({
      against: { kind: "agent_turn", thread_id: "thr_1", turn_id: "turn_2" },
    });
    expect(seen[1]).toMatchObject({
      type: "fs_write",
      content: "turn 1\n",
      base_etag: "after-turn-2",
    });
    expect(seen.some((request) => request.type === "fs_delete")).toBe(false);
  });

  const created: FsTurnFile = {
    ...file,
    path: "tests/new.ts",
    before_etag: null,
    baseline: "absent",
  };

  const createdDiff: FsDiff = { ...turnDiff, path: created.path, before: null, baseline: "absent" };

  test("deletes a file the turn created, guarded by the listed etag", async () => {
    const seen: ClientRequest[] = [];
    const result = await revertFile(
      async (request) => {
        seen.push(request);
        if (request.type === "fs_diff") return { type: "fs_diff", diff: createdDiff };
        return {
          type: "fs_deleted",
          result: { path: "tests/new.ts", trash_id: "t1", trashed_to: "/tmp" },
        };
      },
      thread,
      "turn_2",
      created,
      null,
    );
    expect(result.outcome).toBe("deleted");
    // The read says how large it is. The daemon's own check is the only one of the
    // bytes: after the read there is a gap for another save.
    expect(seen.map((request) => request.type)).toEqual(["fs_diff", "fs_delete"]);
    expect(seen[1]).toMatchObject({
      type: "fs_delete",
      revert: turnDiff.against,
      path: "tests/new.ts",
      base_etag: "after",
    });
  });

  test("does not delete a created file that is too large to show", async () => {
    const sent: string[] = [];
    const result = await revertFile(
      async (request) => {
        sent.push(request.type);
        return { type: "fs_diff", diff: { ...createdDiff, after: null, too_large: true } };
      },
      thread,
      "turn_2",
      created,
      null,
    );
    expect(result.outcome).toBe("skipped");
    expect(result.message).toContain("too large to show");
    expect(sent).toEqual(["fs_diff"]);
  });

  test("never deletes an existing file too large to snapshot (null before_etag)", async () => {
    // The daemon writes a null `before_etag` for a file over 8 MiB that
    // existed before the turn; only `baseline: "absent"` proves creation.
    for (const baseline of ["unavailable", "present"] as const) {
      const seen: ClientRequest[] = [];
      const result = await revertFile(
        async (request) => {
          seen.push(request);
          return { type: "ack" };
        },
        thread,
        "turn_2",
        { ...file, path: "data/big.bin", before_etag: null, baseline },
        null,
      );
      expect(result.outcome).toBe("skipped");
      expect(result.message).toContain("did not keep");
      expect(seen).toEqual([]);
    }
  });

  test("never deletes on an older daemon's list, which cannot prove creation", async () => {
    const seen: ClientRequest[] = [];
    const result = await revertFile(
      async (request) => {
        seen.push(request);
        return { type: "ack" };
      },
      thread,
      "turn_2",
      { path: "tests/new.ts", before_etag: null, after_etag: "e", added: 1, removed: 0 },
      null,
    );
    expect(result.outcome).toBe("skipped");
    expect(result.message).toContain("too old");
    expect(seen).toEqual([]);
  });

  test("reports a daemon that cannot check the etag as an update, not a delete", async () => {
    // The client refuses the frame for a daemon without `guarded_delete`.
    const result = await revertFile(
      async () => {
        throw new ReinRequestError({
          code: "unsupported",
          message: "This computer can't safely delete a file a turn created yet.",
          hint: "Update rein on that computer, then revert again. Nothing was deleted.",
        });
      },
      thread,
      "turn_2",
      created,
      null,
    );
    expect(result.outcome).toBe("failed");
    expect(result.message).toContain("Update rein");
  });

  test("keeps the link explanation when the daemon refuses a revert", async () => {
    const result = await revertFile(
      async () => {
        throw new ReinRequestError({
          code: "conflict",
          message: "Folder is a link. Check its target.",
          hint: null,
        });
      },
      thread,
      "turn_2",
      created,
      null,
    );
    expect(result.message).toContain("link");
  });

  test("reports the daemon's own etag refusal as a change, not a crash", async () => {
    const result = await revertFile(
      async () => {
        throw new ReinRequestError({
          code: "conflict",
          message: "changed after review",
          hint: null,
        });
      },
      thread,
      "turn_2",
      created,
      null,
    );
    expect(result.outcome).toBe("failed");
    expect(result.message).toContain("changed after");
  });

  test("skips a created file that is already gone", async () => {
    const seen: ClientRequest[] = [];
    const result = await revertFile(
      async (request) => {
        seen.push(request);
        if (request.type === "fs_diff") {
          return { type: "fs_diff", diff: { ...createdDiff, after: null } };
        }
        throw new ReinRequestError({ code: "not_found", message: "gone", hint: null });
      },
      thread,
      "turn_2",
      created,
      null,
    );
    expect(result.outcome).toBe("skipped");
    expect(result.message).toContain("already gone");
  });

  test("never deletes a file that existed before the turn, even with no saved bytes", async () => {
    const seen: ClientRequest[] = [];
    const result = await revertFile(
      async (request) => {
        seen.push(request);
        return { type: "fs_diff", diff: { ...turnDiff, before: null } };
      },
      thread,
      "turn_2",
      file,
      null,
    );
    expect(result.outcome).toBe("skipped");
    expect(seen.map((request) => request.type)).toEqual(["fs_diff"]);
  });

  test("restores a file the turn deleted only while it is still gone", async () => {
    const seen: ClientRequest[] = [];
    await revertFile(
      async (request) => {
        seen.push(request);
        return written("tests/setup.ts");
      },
      thread,
      "turn_2",
      { ...file, after_etag: null },
      turnDiff,
    );
    expect(seen[0]).toMatchObject({ type: "fs_write", content: "old\n", base_etag: null });
  });

  test("reports a write conflict instead of pretending the revert worked", async () => {
    const result = await revertFile(
      async () => ({
        type: "fs_written",
        result: {
          path: "tests/setup.ts",
          etag: "moved",
          size_bytes: 4,
          modified_at: null,
          conflict: {
            expected_etag: "after",
            current_etag: "moved",
            current_content: "newer\n",
            current_encoding: "utf-8",
          },
        },
      }),
      thread,
      "turn_2",
      file,
      turnDiff,
    );
    expect(result.outcome).toBe("failed");
    expect(result.message).toContain("changed");
  });

  test("refuses to revert a binary diff", async () => {
    const seen: ClientRequest[] = [];
    const result = await revertFile(
      async (request) => {
        seen.push(request);
        return { type: "ack" };
      },
      thread,
      "turn_2",
      file,
      { ...turnDiff, binary: true },
    );
    expect(result.outcome).toBe("skipped");
    expect(seen).toHaveLength(0);
  });

  test("fetches the turn's diff when the caller has not loaded one", async () => {
    const seen: ClientRequest[] = [];
    const result = await revertFile(
      async (request) => {
        seen.push(request);
        return request.type === "fs_diff"
          ? { type: "fs_diff", diff: turnDiff }
          : written("tests/setup.ts");
      },
      thread,
      "turn_2",
      file,
      null,
    );
    expect(seen[0]?.type).toBe("fs_diff");
    expect(result.outcome).toBe("reverted");
  });

  test("keeps going when one file fails", async () => {
    const results = await revertFiles(
      async (request) =>
        request.type === "fs_write" && request.path === "tests/setup.ts"
          ? { type: "ack" }
          : written("b"),
      thread,
      "turn_2",
      [file, { ...file, path: "b" }],
      { "tests/setup.ts": turnDiff, b: { ...turnDiff, path: "b" } },
    );
    expect(results.map((item) => item.outcome)).toEqual(["failed", "reverted"]);
  });
});

describe("revertDeletes", () => {
  test("only a recorded absence that is still there is a delete", () => {
    expect(revertDeletes({ ...file, before_etag: null, baseline: "absent" })).toBe(true);
    expect(revertDeletes(file)).toBe(false);
    // Too large to snapshot, or an older daemon: never a delete.
    expect(revertDeletes({ ...file, before_etag: null, baseline: "unavailable" })).toBe(false);
    expect(revertDeletes({ ...file, before_etag: null })).toBe(false);
    expect(
      revertDeletes({ ...file, before_etag: null, after_etag: null, baseline: "absent" }),
    ).toBe(false);
  });
});

describe("revertBlock", () => {
  test("only restorable bytes or a proven creation qualify", () => {
    expect(revertBlock(file)).toBeNull();
    expect(revertBlock({ ...file, before_etag: null, baseline: "absent" })).toBeNull();
    // A file the turn created, without a checkpoint to prove it: no Revert.
    expect(revertBlock({ ...file, before_etag: null, baseline: "unavailable" })).toBe("noCopy");
    // Modified, but first seen after the turn changed it.
    expect(revertBlock({ ...file, baseline: "unavailable" })).toBe("noCopy");
    expect(revertBlock({ ...file, before_etag: null, baseline: "present" })).toBe("noCopy");
    expect(revertBlock({ ...file, before_etag: null, after_etag: null, baseline: "absent" })).toBe(
      "gone",
    );
    const { baseline: _, ...legacy } = file;
    expect(revertBlock(legacy)).toBe("update");
  });
});

describe("loadDiffsBounded", () => {
  test("never has more than four in flight, and keeps list order", async () => {
    let inFlight = 0;
    let most = 0;
    const started: string[] = [];
    const landed: string[] = [];
    const paths = Array.from({ length: 12 }, (_, index) => `f${index}.ts`);
    await new Promise<void>((resolve) => {
      loadDiffsBounded(
        paths,
        async (path) => {
          started.push(path);
          inFlight += 1;
          most = Math.max(most, inFlight);
          await new Promise((next) => setTimeout(next, 1));
          inFlight -= 1;
          if (path === "f3.ts") throw new Error("one diff failed");
          return { ...modified, path };
        },
        (path, diff) => {
          landed.push(`${path}:${diff ? "ok" : "none"}`);
          if (landed.length === paths.length) resolve();
        },
        () => false,
        { open: 0, next: () => undefined },
      );
    });
    expect(most).toBe(4);
    expect(started).toEqual(paths);
    expect(landed).toContain("f3.ts:none");
  });

  test("four that hang do not hold back another comparison until they time out", async () => {
    vi.useFakeTimers();
    try {
      const queue: DiffQueue = { open: 0, next: () => undefined };
      const started: string[] = [];
      const landed: string[] = [];
      const answers: Array<() => void> = [];
      let isLeft = false;
      const hang = (path: string) =>
        new Promise<FsDiff | null>((resolve) => {
          started.push(path);
          answers.push(() => resolve(null));
        });
      loadDiffsBounded(
        ["a", "b", "c", "d", "e"],
        hang,
        () => {},
        () => isLeft,
        queue,
      );
      isLeft = true;
      const load = async (path: string) => {
        started.push(path);
        return { ...modified, path };
      };
      loadDiffsBounded(
        ["x", "y"],
        load,
        (path) => landed.push(path),
        () => false,
        queue,
      );
      await vi.advanceTimersByTimeAsync(DIFF_PLACE_MS - 1);
      expect(started).toEqual(["a", "b", "c", "d"]);
      await vi.advanceTimersByTimeAsync(1);
      expect(started).toEqual(["a", "b", "c", "d", "x", "y"]);
      expect(landed).toEqual(["x", "y"]);
      // They gave their places up once: an answer after that frees no other one.
      for (const answer of answers) answer();
      await vi.advanceTimersByTimeAsync(DIFF_PLACE_MS);
      expect(queue.open).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });

  test("stops asking once cancelled", async () => {
    let cancelled = false;
    const started: string[] = [];
    loadDiffsBounded(
      ["a", "b", "c", "d"],
      async (path) => {
        started.push(path);
        cancelled = true;
        return null;
      },
      () => {},
      () => cancelled,
      { open: 0, next: () => undefined },
    );
    await new Promise((resolve) => setTimeout(resolve, 5));
    expect(started).toEqual(["a"]);
  });
});

test("puts nothing back over a file that is too large to show", async () => {
  const sent: string[] = [];
  const against = againstFor("agent", thread, "turn_1");
  const reverted = await revertFile(
    async (request) => {
      sent.push(request.type);
      const sides = { before: "small\n", after: null, binary: false, too_large: true };
      return {
        type: "fs_diff",
        diff: { path: file.path, against, label: "Turn", note: null, ...sides },
      };
    },
    thread,
    "turn_1",
    { ...file, before_etag: "small", after_etag: "grown", baseline: "present" },
    null,
  );
  expect(reverted.outcome).toBe("skipped");
  expect(sent).toEqual(["fs_diff"]);
});
