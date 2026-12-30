import { PlusIcon, Trash2Icon, UploadIcon } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Textarea } from "@/components/ui/textarea";
import type {
  HarnessKind,
  HostId,
  McpImportConflict,
  McpImportNotes,
  McpServerView,
  McpSharePolicy,
  McpTestCallResult,
  McpToolInfo,
  McpTransportInput,
  McpTransportView,
} from "@/gen";
import { useOpenedOn } from "@/hooks/use-opened-on";
import { HARNESS_LABELS } from "@/lib/entities";
import { hostEnabled } from "@/lib/host-switch";
import { formatList, formatNumber } from "@/lib/i18n";
import { useApp } from "@/lib/store/appStore";
import { mcpServerChanged, normaliseMcpName, transportChanged } from "./editor";
import { type ConflictChoice, conflictResolution } from "./labels";
import {
  applyMcpImport,
  createMcpServer,
  detectMcpImports,
  getMcpState,
  loadMcpServers,
  loadMcpTools,
  type McpHarnessScan,
  mcpEditsSupported,
  removeMcpServer,
  resolveMcpConflict,
  shareMcpServer,
  testMcpTool,
  thisHub,
  updateMcpServer,
  useDetectedMcpImports,
  useMcp,
} from "./store";

function FieldLabel({
  children,
  htmlFor,
  hint,
}: {
  children: React.ReactNode;
  htmlFor?: string;
  hint?: string;
}) {
  return (
    <label htmlFor={htmlFor} className="flex items-baseline justify-between">
      <span className="text-xs text-[var(--fg-3)]">{children}</span>
      {hint ? <span className="text-xs text-[var(--fg-3)]">{hint}</span> : null}
    </label>
  );
}

/** Example values for the placeholders: code, so the same in every language. */
const EXAMPLE_ARGS = "-y\n@modelcontextprotocol/server-github";
const EXAMPLE_ALLOWED_TOOLS = "search, read_file";
const EXAMPLE_CONFIRM_TOOLS = "write_file, run";

type SecretRow = { id: string; name: string; value: string };

let secretSeq = 0;

function newSecretRow(name = "", value = ""): SecretRow {
  secretSeq += 1;
  return { id: `secret-${secretSeq}`, name, value };
}

function secretRows(transport: McpTransportView | undefined): SecretRow[] {
  if (!transport) return [newSecretRow()];
  const names = transport.type === "stdio" ? transport.env_keys : transport.header_keys;
  return names.length > 0 ? names.map((name) => newSecretRow(name)) : [newSecretRow()];
}

function splitList(value: string): string[] {
  return value
    .split(/[\n,]/)
    .map((entry) => entry.trim())
    .filter(Boolean);
}

// ---------------------------------------------------------------------------
// Add / edit
// ---------------------------------------------------------------------------

export function McpServerDialog({
  open,
  server,
  onClose,
  onSaved,
  onImport,
}: {
  open: boolean;
  server: McpServerView | null;
  onClose: () => void;
  onSaved?: (name: string) => void;
  /** Offered when adding: switches to importing what the harnesses already have. */
  onImport?: () => void;
}) {
  // What is typed stays to be copied, though it is sent to no other computer.
  const isReplaced = useOpenedOn(open);
  const detected = useDetectedMcpImports(open && !server && onImport ? "add" : null);
  const found = detected && detected.count > 0 ? detected : null;
  const [name, setName] = useState("");
  const [kind, setKind] = useState<McpTransportInput["type"]>("stdio");
  const [command, setCommand] = useState("");
  const [args, setArgs] = useState("");
  const [cwd, setCwd] = useState("");
  const [url, setUrl] = useState("");
  const { t } = useTranslation(["dialogs", "common", "shell"]);
  const [secrets, setSecrets] = useState<SecretRow[]>([newSecretRow()]);
  const [saving, setSaving] = useState(false);
  const [problem, setProblem] = useState<
    "nameRequired" | "urlRequired" | "commandRequired" | "refused" | "nameTaken" | null
  >(null);
  // Editing: the server as the form was filled from it. Saves are checked
  // against it, so a server removed or changed elsewhere since is never
  // brought back or reverted (t3code #52292, #52388).
  const [base, setBase] = useState<McpServerView | null>(server);
  // Once the server is gone the editor stays refused, even if a server with
  // the same name appears later: that is another server.
  const [gone, setGone] = useState(false);
  const [changedOnSave, setChangedOnSave] = useState(false);
  // Only the server this dialog was opened for: a base left from an earlier
  // opening never marks this one gone or changed.
  const editing = base && server && base.id === server.id ? base : null;
  const editingId = editing?.id ?? null;
  const live = useMcp((state) =>
    editingId ? (state.servers.find((entry) => entry.id === editingId) ?? null) : null,
  );
  const listReady = useMcp((state) => !state.loading && state.error === null);
  const changed = Boolean(editing && live && mcpServerChanged(editing, live)) || changedOnSave;
  const canRename = !server || mcpEditsSupported();

  const fill = useCallback((from: McpServerView | null) => {
    const transport = from?.transport;
    setName(from?.name ?? "");
    setKind(transport?.type ?? "stdio");
    setCommand(transport?.type === "stdio" ? transport.command : "");
    setArgs(transport?.type === "stdio" ? transport.args.join("\n") : "");
    setCwd(transport?.type === "stdio" ? (transport.cwd ?? "") : "");
    setUrl(transport && transport.type !== "stdio" ? transport.url : "");
    setSecrets(secretRows(transport));
    setBase(from);
    setChangedOnSave(false);
    setProblem(null);
  }, []);

  useEffect(() => {
    if (!open) return;
    fill(server);
    setGone(false);
    setSaving(false);
  }, [open, server, fill]);

  useEffect(() => {
    if (open && editingId && !live && listReady) setGone(true);
  }, [open, editingId, live, listReady]);

  // Fills the form again from the version saved elsewhere.
  const reload = () => {
    if (live) fill(live);
  };

  const isStdio = kind === "stdio";
  const secretKind = isStdio ? "env" : "headers";

  const submit = async () => {
    // An edit is never saved as an Add.
    if (server && !editing) return;
    const trimmed = name.trim();
    if (!trimmed) {
      setProblem("nameRequired");
      return;
    }
    if (!isStdio && !url.trim()) {
      setProblem("urlRequired");
      return;
    }
    if (isStdio && !command.trim()) {
      setProblem("commandRequired");
      return;
    }
    const rows = secrets.filter((row) => row.name.trim());
    const transport: McpTransportInput = isStdio
      ? {
          type: "stdio",
          command: command.trim(),
          args: args
            .split("\n")
            .map((entry) => entry.trim())
            .filter(Boolean),
          cwd: cwd.trim() || null,
          env: rows.map((row) => ({
            name: row.name.trim(),
            value: row.value === "" ? null : row.value,
          })),
        }
      : {
          type: kind as "http" | "sse",
          url: url.trim(),
          headers: rows.map((row) => ({
            name: row.name.trim(),
            value: row.value === "" ? null : row.value,
          })),
        };
    setSaving(true);
    setProblem(null);
    const result = editing
      ? await updateMcpServer(editing, {
          ...(canRename && normaliseMcpName(trimmed) !== editing.name ? { name: trimmed } : {}),
          ...(transportChanged(editing.transport, transport) ? { transport } : {}),
        })
      : await createMcpServer({
          name: trimmed,
          transport,
          tags: [],
          enabled: { by_harness: [], by_machine: [] },
        });
    setSaving(false);
    if (result.ok) {
      onClose();
      onSaved?.(result.server.name);
    } else if (result.reason === "gone") setGone(true);
    else if (result.reason === "changed") setChangedOnSave(true);
    else setProblem(result.reason === "nameTaken" ? "nameTaken" : "refused");
  };
  const blocked = isReplaced || (Boolean(server) && (gone || changed));

  return (
    <Dialog open={open} onOpenChange={(value) => (value ? undefined : onClose())}>
      <DialogContent size="lg">
        <DialogHeader>
          <DialogTitle>
            {server ? t("mcp.server.titleEdit", { name: server.name }) : t("mcp.server.titleAdd")}
          </DialogTitle>
          <DialogDescription>{t("mcp.server.description")}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          {/* Keep import within reach even after starting a manual setup. */}
          {onImport && !server ? (
            <div className="q-banner wrap" style={{ margin: 0 }}>
              <span className="ic">
                <UploadIcon className="q-icon s14" aria-hidden />
              </span>
              <span className="grow" role="status">
                {found
                  ? t("mcp.server.detected", {
                      count: found.count,
                      harnesses: formatList(
                        found.harnesses.map((harness) => HARNESS_LABELS[harness]),
                      ),
                    })
                  : t("mcp.server.importHint")}
              </span>
              <Button variant="link" onClick={onImport}>
                {t("mcp.server.importInstead")}
              </Button>
            </div>
          ) : null}
          <div className="grid gap-3">
            <div className="flex flex-col gap-1">
              <FieldLabel htmlFor="mcp-name">{t("fields.name")}</FieldLabel>
              <Input
                id="mcp-name"
                value={name}
                onChange={(event) => setName(event.target.value)}
                placeholder="github"
                autoComplete="off"
                spellCheck={false}
                readOnly={!canRename}
                aria-describedby={canRename ? undefined : "mcp-name-hint"}
              />
              {canRename ? null : (
                <span id="mcp-name-hint" className="text-xs text-[var(--fg-3)]">
                  {t("mcp.server.renameNeedsUpdate")}
                </span>
              )}
            </div>

            <div className="flex flex-col gap-1">
              <FieldLabel>{t("mcp.server.transport")}</FieldLabel>
              <SegmentedControl
                className="self-start"
                aria-label={t("mcp.server.transport")}
                value={kind}
                onValueChange={(value) => {
                  if (value) setKind(value as typeof kind);
                }}
              >
                {(["stdio", "http", "sse"] as const).map((option) => (
                  <SegmentedControlItem key={option} value={option}>
                    {option === "stdio" ? "stdio" : option.toUpperCase()}
                  </SegmentedControlItem>
                ))}
              </SegmentedControl>
            </div>

            {isStdio ? (
              <>
                <div className="flex flex-col gap-1">
                  <FieldLabel htmlFor="mcp-command">{t("mcp.server.command")}</FieldLabel>
                  <Input
                    id="mcp-command"
                    value={command}
                    onChange={(event) => setCommand(event.target.value)}
                    placeholder="npx"
                    spellCheck={false}
                  />
                </div>
                <div className="flex flex-col gap-1">
                  <FieldLabel htmlFor="mcp-args" hint={t("mcp.server.argsHint")}>
                    {t("fields.arguments")}
                  </FieldLabel>
                  <Textarea
                    id="mcp-args"
                    value={args}
                    onChange={(event) => setArgs(event.target.value)}
                    placeholder={EXAMPLE_ARGS}
                    spellCheck={false}
                    className="min-h-[64px] font-mono text-xs"
                  />
                </div>
                <div className="flex flex-col gap-1">
                  <FieldLabel htmlFor="mcp-cwd" hint={t("fields.optional")}>
                    {t("mcp.server.cwd")}
                  </FieldLabel>
                  <Input
                    id="mcp-cwd"
                    value={cwd}
                    onChange={(event) => setCwd(event.target.value)}
                    placeholder="~/code/api"
                    spellCheck={false}
                  />
                </div>
              </>
            ) : (
              <div className="flex flex-col gap-1">
                <FieldLabel htmlFor="mcp-url">{t("mcp.server.url")}</FieldLabel>
                <Input
                  id="mcp-url"
                  value={url}
                  onChange={(event) => setUrl(event.target.value)}
                  placeholder="http://127.0.0.1:8931/mcp"
                  spellCheck={false}
                />
              </div>
            )}

            <div className="flex flex-col gap-1">
              <FieldLabel hint={t("mcp.server.secretsHint")}>
                {t(`mcp.server.${secretKind}.heading`)}
              </FieldLabel>
              <div className="flex flex-col gap-1.5">
                {secrets.map((row, index) => (
                  <div key={row.id} className="flex items-center gap-1.5">
                    <Input
                      value={row.name}
                      aria-label={t(`mcp.server.${secretKind}.name`, { index: index + 1 })}
                      placeholder="GITHUB_TOKEN"
                      spellCheck={false}
                      onChange={(event) =>
                        setSecrets((current) =>
                          current.map((entry, position) =>
                            position === index ? { ...entry, name: event.target.value } : entry,
                          ),
                        )
                      }
                    />
                    <Input
                      value={row.value}
                      type="password"
                      aria-label={t(`mcp.server.${secretKind}.value`, { index: index + 1 })}
                      placeholder={
                        row.name && server ? t("mcp.server.unchanged") : t("mcp.server.value")
                      }
                      autoComplete="new-password"
                      onChange={(event) =>
                        setSecrets((current) =>
                          current.map((entry, position) =>
                            position === index ? { ...entry, value: event.target.value } : entry,
                          ),
                        )
                      }
                    />
                    <button
                      type="button"
                      className="q-ibtn"
                      aria-label={t(`mcp.server.${secretKind}.remove`, { index: index + 1 })}
                      onClick={() =>
                        setSecrets((current) =>
                          current.length === 1
                            ? [newSecretRow()]
                            : current.filter((_, position) => position !== index),
                        )
                      }
                    >
                      <Trash2Icon className="q-icon s14" aria-hidden />
                    </button>
                  </div>
                ))}
                <button
                  type="button"
                  className="q-btn ghost q-inline-start"
                  style={{ alignSelf: "flex-start" }}
                  onClick={() => setSecrets((current) => [...current, newSecretRow()])}
                >
                  <PlusIcon className="q-icon s14" aria-hidden /> {t("mcp.server.addRow")}
                </button>
              </div>
            </div>

            {problem && !isReplaced ? (
              <div className="q-banner err">{t(`mcp.server.problems.${problem}`)}</div>
            ) : null}
            {isReplaced ? (
              <div className="q-banner err" role="alert">
                {t("shell:computerReplaced.stays")}
              </div>
            ) : server && gone ? (
              <div className="q-banner err" role="alert">
                {t("mcp.server.problems.gone")}
              </div>
            ) : server && changed ? (
              <div className="q-banner wrap" role="alert" style={{ margin: 0 }}>
                <span className="grow">{t("mcp.server.problems.changed")}</span>
                {live ? (
                  <Button variant="link" onClick={reload}>
                    {t("mcp.server.reload")}
                  </Button>
                ) : null}
              </div>
            ) : null}
          </div>
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            {t("common:cancel")}
          </Button>
          <Button onClick={() => void submit()} disabled={saving || blocked}>
            <SwapLabel
              labels={[t("mcp.server.add"), t("common:saving"), t("common:saveChanges")]}
              on={saving ? 1 : server ? 2 : 0}
            />
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

/** A server name and config found in one or more harnesses. */
type FoundServer = {
  key: string;
  name: string;
  transport: McpTransportView;
  notes: McpImportNotes | undefined;
  harnesses: HarnessKind[];
};

/** What the user picked in the import dialog. */
type ImportChoices = {
  checked: Record<string, boolean>;
  resolutions: Record<string, ConflictChoice>;
  renames: Record<string, string>;
};

/** An incoming config that differs from the server rein already has. */
type FoundConflict = { key: string; conflict: McpImportConflict; harnesses: HarnessKind[] };

/**
 * Whether two harnesses hold the same config. Previews carry secret names, not
 * values, so a config with secrets is never called the same as another: the
 * two may hold different accounts' credentials.
 */
function sameTransport(left: McpTransportView, right: McpTransportView): boolean {
  const secrets = (transport: McpTransportView) =>
    transport.type === "stdio" ? transport.env_keys.length : transport.header_keys.length;
  if (secrets(left) > 0 || secrets(right) > 0) return false;
  return JSON.stringify(left) === JSON.stringify(right);
}

/**
 * Whether importing from either harness gives the same server. One that is off,
 * or takes values from variables, is its own choice.
 */
function sameImport(
  left: { transport: McpTransportView; notes?: McpImportNotes | undefined },
  right: { transport: McpTransportView; notes?: McpImportNotes | undefined },
): boolean {
  const reads = (left.notes?.reads?.length ?? 0) + (right.notes?.reads?.length ?? 0);
  return (
    reads === 0 &&
    Boolean(left.notes?.off) === Boolean(right.notes?.off) &&
    sameTransport(left.transport, right.transport)
  );
}

/**
 * Builds the dialog's rows. The same name and config in several harnesses is
 * one row; the same name with different configs is one row each, and only one
 * of them can be checked because rein keeps one server per name. Each row is
 * imported from the first harness that has it.
 */
function collectFound(scans: McpHarnessScan[]) {
  const servers: FoundServer[] = [];
  const conflicts: FoundConflict[] = [];
  for (const scan of scans) {
    // Names this harness already lists as a candidate, new or not.
    const listed = new Set<string>();
    for (const candidate of scan.preview?.candidates ?? []) {
      listed.add(candidate.name);
      if (candidate.existing) continue;
      const same = servers.find((row) => row.name === candidate.name && sameImport(row, candidate));
      if (same) same.harnesses.push(scan.harness);
      else
        servers.push({
          key: `${scan.harness}:${candidate.name}`,
          name: candidate.name,
          transport: candidate.transport,
          notes: candidate.notes,
          harnesses: [scan.harness],
        });
    }
    for (const conflict of scan.preview?.conflicts ?? []) {
      // Two files of one harness disagreeing is not a conflict with rein, and
      // the daemon imports only a harness's first entry for a name; so only
      // that first entry is offered.
      if (listed.has(conflict.name)) continue;
      listed.add(conflict.name);
      const same = conflicts.find(
        (row) =>
          row.conflict.name === conflict.name &&
          sameImport(
            { transport: row.conflict.incoming, notes: row.conflict.notes },
            { transport: conflict.incoming, notes: conflict.notes },
          ),
      );
      if (same) same.harnesses.push(scan.harness);
      else
        conflicts.push({
          key: `${scan.harness}:${conflict.name}`,
          conflict,
          harnesses: [scan.harness],
        });
    }
  }
  return { servers, conflicts };
}

function suggestedRename(conflict: McpImportConflict): string {
  const option = conflict.options.find((entry) => entry.action === "rename");
  return option?.action === "rename" ? option.name : "";
}

/** What importing a server does that its command or address does not show. */
function ImportNotes({ id, notes }: { id: string; notes: McpImportNotes | undefined }) {
  const { t } = useTranslation("dialogs");
  if (!notes) return null;
  const missing = notes.missing ?? [];
  const read = (notes.reads ?? []).filter((name) => !missing.includes(name));
  return (
    <div id={id} className="wrap-anywhere">
      {notes.off ? <div className="s">{t("mcp.import.off")}</div> : null}
      {read.length > 0 ? (
        <div className="s">{t("mcp.import.reads", { names: formatList(read) })}</div>
      ) : null}
      {missing.length > 0 ? (
        <div className="s">{t("mcp.import.missing", { names: formatList(missing) })}</div>
      ) : null}
    </div>
  );
}

/** Lists the servers every harness already has, read as soon as it opens. */
export function McpImportDialog({
  open,
  onClose,
  onImported,
}: {
  open: boolean;
  onClose: () => void;
  onImported?: (name: string) => void;
}) {
  useOpenedOn(open, onClose);
  const hosts = useApp((state) => state.hosts);
  const localHostId = useApp((state) => state.localHostId);
  const known = useMcp((state) => state.servers);
  const { t } = useTranslation(["dialogs", "common"]);
  const [workspace, setWorkspace] = useState("");
  const [scans, setScans] = useState<McpHarnessScan[] | null>(null);
  // Applying re-reads the same files, so it uses the folder that was scanned,
  // not whatever has been typed into the field since.
  const [scannedWorkspace, setScannedWorkspace] = useState<string | null>(null);
  const [checked, setChecked] = useState<Record<string, boolean>>({});
  const [resolutions, setResolutions] = useState<Record<string, ConflictChoice>>({});
  const [renames, setRenames] = useState<Record<string, string>>({});
  /** After an import that left some out: the names among them that rein has by now. */
  const [problem, setProblem] = useState<string[] | null>(null);
  // Reading and importing are separate steps: a second scan must not say
  // "Importing…", and an import must not show placeholders.
  const [phase, setPhase] = useState<"idle" | "reading" | "importing">("idle");
  const busy = phase !== "idle";
  // Bumped by every scan, by closing and by leaving the page, so a scan or import still running
  // from an earlier opening never touches this one.
  const session = useRef(0);

  // `keep` carries the user's choices across a scan after a failed import:
  // rows still listed keep them, and rows new to the list start unchecked.
  const scan = useCallback(async (root: string | null, keep?: ImportChoices) => {
    session.current += 1;
    const run = session.current;
    setPhase("reading");
    setProblem(null);
    setScans(null);
    const result = await detectMcpImports(root);
    if (run !== session.current) return false;
    setPhase("idle");
    setScans(result);
    setScannedWorkspace(root);
    const found = collectFound(result);
    const first = new Set<string>();
    const nextChecked: Record<string, boolean> = {};
    for (const row of found.servers) {
      nextChecked[row.key] = keep ? Boolean(keep.checked[row.key]) : !first.has(row.name);
      first.add(row.name);
    }
    const still = new Set(found.conflicts.map((row) => row.key));
    const kept = <T,>(values: Record<string, T> | undefined) =>
      Object.fromEntries(Object.entries(values ?? {}).filter(([key]) => still.has(key)));
    setChecked(nextChecked);
    setResolutions(kept(keep?.resolutions));
    setRenames(kept(keep?.renames));
    return true;
  }, []);

  // A layout effect, so a reopened dialog never paints its last list first.
  useLayoutEffect(() => {
    if (!open) return;
    setWorkspace("");
    void scan(null);
    return () => {
      session.current += 1;
    };
  }, [open, scan]);

  const host = localHostId ? hosts[localHostId] : Object.values(hosts)[0];
  const { servers, conflicts } = collectFound(scans ?? []);
  const failed = (scans ?? []).filter((entry) => entry.error);
  const skipped = (scans ?? []).flatMap((entry) => {
    const names = new Set(entry.preview?.skipped?.map((server) => server.name));
    return names.size > 0 ? [{ harness: entry.harness, names: [...names] }] : [];
  });
  const choiceOf = (key: string) => resolutions[key] ?? "keep_mine";
  const picked = servers.filter((row) => checked[row.key]);
  const settling = conflicts.filter((row) => choiceOf(row.key) !== "keep_mine");

  // A rename makes a new server, so its name must be free: not in rein, not
  // being imported, and not another rename's.
  const renameTarget = (key: string) => (renames[key] ?? "").trim().toLowerCase();
  const taken = new Set([
    ...known.map((server) => server.name),
    ...picked.map((row) => row.name.toLowerCase()),
  ]);
  const renameProblem = (key: string): "renameBlank" | "renameTaken" | null => {
    const target = renameTarget(key);
    if (!target) return "renameBlank";
    const twice = settling.some(
      (row) =>
        row.key !== key && choiceOf(row.key) === "rename" && renameTarget(row.key) === target,
    );
    return taken.has(target) || twice ? "renameTaken" : null;
  };
  const blocked = settling.some(
    (row) => choiceOf(row.key) === "rename" && renameProblem(row.key) !== null,
  );
  const count = picked.length + settling.length;

  const toggle = (row: FoundServer, value: boolean) =>
    setChecked((current) => {
      const next = { ...current, [row.key]: value };
      if (value) {
        for (const other of servers) {
          if (other.name === row.name && other.key !== row.key) next[other.key] = false;
        }
      }
      return next;
    });

  const choose = (row: FoundConflict, choice: ConflictChoice) => {
    setResolutions((current) => {
      const next = { ...current, [row.key]: choice };
      // Only one incoming config can replace rein's.
      if (choice === "use_theirs") {
        for (const other of conflicts) {
          if (
            other.key !== row.key &&
            other.conflict.name === row.conflict.name &&
            next[other.key] === "use_theirs"
          ) {
            next[other.key] = "keep_mine";
          }
        }
      }
      return next;
    });
    if (choice === "rename" && renames[row.key] === undefined) {
      setRenames((current) => ({ ...current, [row.key]: suggestedRename(row.conflict) }));
    }
  };

  const apply = async () => {
    const run = session.current;
    const live = () => run === session.current;
    // Every step is for the computer that was scanned, whichever is in front by then.
    const hub = thisHub();
    setPhase("importing");
    setProblem(null);
    let ok = true;
    const taken: string[] = [];
    const missing: string[] = [];
    // Conflicts settled here; the scan after a failure must not offer them again.
    const settled = new Set<string>();
    const byHarness = new Map<HarnessKind, string[]>();
    for (const row of picked) {
      const harness = row.harnesses[0];
      if (harness) byHarness.set(harness, [...(byHarness.get(harness) ?? []), row.name]);
    }
    for (const [harness, names] of byHarness) {
      const scanned = scans?.find((entry) => entry.harness === harness)?.preview;
      if (scanned?.selective) {
        const added = await applyMcpImport(harness, scannedWorkspace, names, hub);
        // A name that left the harness's file since the scan, or that rein has now, is not added.
        if (added) missing.push(...names.filter((name) => !added.includes(name.toLowerCase())));
        ok = ok && added !== null && missing.length === 0;
      } else {
        // An older daemon imports every candidate whatever `names` says, so
        // the checked ones go one at a time, which every daemon supports.
        for (const name of names) {
          // Without selective import every write replaces, so a name rein
          // gained since the scan is left for the scan after this to show.
          const added = await resolveMcpConflict(
            harness,
            name,
            { action: "use_theirs" },
            scannedWorkspace,
            "import",
            hub,
          );
          if (added === "taken") taken.push(name);
          ok = added === true && ok;
          if (!live()) return;
        }
      }
      if (!live()) return;
    }
    for (const row of settling) {
      const harness = row.harnesses[0];
      const resolution = conflictResolution(choiceOf(row.key), renames[row.key] ?? "");
      if (!harness || !resolution) {
        ok = false;
        continue;
      }
      const { name } = row.conflict;
      if (await resolveMcpConflict(harness, name, resolution, scannedWorkspace, "conflict", hub)) {
        settled.add(row.key);
      } else {
        ok = false;
      }
      if (!live()) return;
    }
    if (ok) {
      setPhase("idle");
      onClose();
      // Only one row can open. Follow the first chosen server, including a
      // conflict imported under a new name, after the whole import succeeds.
      const first = settling[0];
      const name =
        picked[0]?.name ??
        (first &&
          (choiceOf(first.key) === "rename" ? renameTarget(first.key) : first.conflict.name));
      if (name) onImported?.(name.toLowerCase());
      return;
    }
    // Read again so the list holds only what is still left to import, keeping
    // the user's choices except for conflicts already settled (a rename that
    // worked must not come back as a taken name).
    const unsettled = <T,>(values: Record<string, T>) =>
      Object.fromEntries(Object.entries(values).filter(([key]) => !settled.has(key)));
    const keep = {
      checked,
      resolutions: unsettled(resolutions),
      renames: unsettled(renames),
    };
    if (missing.length > 0) {
      await loadMcpServers({ force: true });
      if (!live()) return;
      const known = new Set(getMcpState().servers.map((server) => server.name));
      taken.push(...missing.filter((name) => known.has(name.toLowerCase())));
    }
    if (await scan(scannedWorkspace, keep)) setProblem(taken);
  };

  const sources = (harnesses: HarnessKind[]) =>
    formatList(harnesses.map((harness) => HARNESS_LABELS[harness]));

  return (
    <Dialog open={open} onOpenChange={(value) => (value ? undefined : onClose())}>
      <DialogContent size="lg">
        <DialogHeader>
          <DialogTitle>{t("mcp.import.title")}</DialogTitle>
          <DialogDescription>
            {host
              ? t("mcp.import.descriptionOn", { host: host.name })
              : t("mcp.import.description")}
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          {phase === "reading" ? (
            <LoadingState label={t("mcp.import.scanning")} bodyClassName="q-list">
              {["44%", "58%"].map((width) => (
                <div key={width} className="q-li">
                  <Skeleton shape="block" width={14} height={14} />
                  <div className="grow q-skel-text" style={{ gap: 6 }}>
                    <Skeleton width={width} height={10} />
                    <Skeleton width="70%" height={8} />
                  </div>
                </div>
              ))}
            </LoadingState>
          ) : null}

          {failed.map((entry) => (
            <div key={entry.harness} className="q-banner err" style={{ margin: 0 }}>
              {/* The daemon's own text can quote the file, so it is not shown. */}
              {t("mcp.import.unreadable", { harness: HARNESS_LABELS[entry.harness] })}
            </div>
          ))}

          {scans && servers.length + conflicts.length === 0 ? (
            <p className="q-faint">{t("mcp.import.nothingFound")}</p>
          ) : null}

          {servers.length + conflicts.length > 0 ? (
            <div className="q-list">
              {servers.map((row) => (
                <label key={row.key} className="q-li" style={{ cursor: "pointer" }}>
                  <input
                    type="checkbox"
                    className="q-check"
                    checked={Boolean(checked[row.key])}
                    disabled={busy}
                    onChange={(event) => toggle(row, event.target.checked)}
                    aria-label={t("mcp.import.importFrom", {
                      name: row.name,
                      harnesses: sources(row.harnesses),
                    })}
                    aria-describedby={row.notes ? `mcp-import-notes-${row.key}` : undefined}
                  />
                  <div className="grow min-w-0">
                    <div className="t truncate">{row.name}</div>
                    <div className="s truncate">
                      {sources(row.harnesses)} ·{" "}
                      <span className="q-mono">{origin(row.transport)}</span>
                    </div>
                    <ImportNotes id={`mcp-import-notes-${row.key}`} notes={row.notes} />
                  </div>
                </label>
              ))}
              {conflicts.map((row) => {
                const name = row.conflict.name;
                const renaming = choiceOf(row.key) === "rename";
                const why = renaming ? renameProblem(row.key) : null;
                const whyId = `mcp-import-why-${row.key}`;
                const notesId = `mcp-import-notes-${row.key}`;
                return (
                  <div key={row.key} className="q-li flex-wrap">
                    <div className="min-w-0 flex-[1_1_14rem] wrap-anywhere">
                      <div className="t">{name}</div>
                      {/* A rejected new name says why in place of the subtitle. */}
                      {why ? (
                        <div className="s">
                          <span id={whyId} style={{ color: "var(--danger)" }}>
                            {t(`mcp.import.${why}`)}
                          </span>{" "}
                          · {sources(row.harnesses)}
                        </div>
                      ) : (
                        <div className="s">
                          {t("mcp.import.conflict", { harnesses: sources(row.harnesses) })} ·{" "}
                          <span className="q-mono">{origin(row.conflict.incoming)}</span>
                        </div>
                      )}
                      <ImportNotes id={notesId} notes={row.conflict.notes} />
                    </div>
                    <fieldset
                      className="flex min-w-0 flex-wrap gap-x-3 gap-y-1"
                      disabled={busy}
                      aria-describedby={row.conflict.notes ? notesId : undefined}
                    >
                      <legend className="sr-only">
                        {t("mcp.import.resolutionFor", { name, harnesses: sources(row.harnesses) })}
                      </legend>
                      {(["keep_mine", "use_theirs", "rename"] as const).map((value) => (
                        <label
                          key={value}
                          className="inline-flex min-h-7 items-center gap-1.5 phone:min-h-9"
                        >
                          <input
                            type="radio"
                            name={`resolution-${row.key}`}
                            checked={choiceOf(row.key) === value}
                            onChange={() => choose(row, value)}
                          />
                          {t(
                            value === "keep_mine"
                              ? "mcp.import.keepMine"
                              : value === "use_theirs"
                                ? "mcp.import.useTheirs"
                                : "mcp.import.renameTheirs",
                          )}
                        </label>
                      ))}
                    </fieldset>
                    {/* On its own line, so a phone still shows the name and why. */}
                    {renaming ? (
                      <Input
                        className="basis-full"
                        value={renames[row.key] ?? ""}
                        onChange={(event) =>
                          setRenames((current) => ({ ...current, [row.key]: event.target.value }))
                        }
                        placeholder={t("mcp.import.newName")}
                        aria-label={t("mcp.import.newNameFrom", {
                          name,
                          harnesses: sources(row.harnesses),
                        })}
                        disabled={busy}
                        aria-invalid={why ? true : undefined}
                        aria-describedby={why ? whyId : undefined}
                      />
                    ) : null}
                  </div>
                );
              })}
            </div>
          ) : null}

          {skipped.map((entry) => (
            <p key={entry.harness} className="q-faint wrap-anywhere">
              {t("mcp.import.skipped", {
                harness: HARNESS_LABELS[entry.harness],
                names: formatList(entry.names),
              })}
            </p>
          ))}

          {problem ? (
            <div className="q-banner err" style={{ margin: 0 }}>
              {t("mcp.import.problems.partial")}
              {problem.length > 0
                ? ` ${t("mcp.import.problems.taken", { names: formatList(problem) })}`
                : null}
            </div>
          ) : null}

          <form
            className="flex items-center gap-2"
            onSubmit={(event) => {
              event.preventDefault();
              if (!busy) void scan(workspace.trim() || null);
            }}
          >
            <Input
              className="min-w-0 flex-1"
              value={workspace}
              onChange={(event) => setWorkspace(event.target.value)}
              placeholder={t("mcp.import.project")}
              aria-label={t("mcp.import.project")}
              spellCheck={false}
            />
            <Button
              type="submit"
              variant="secondary"
              disabled={busy}
              aria-busy={phase === "reading" || undefined}
            >
              {t("mcp.import.scan")}
            </Button>
          </form>
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            {t("common:cancel")}
          </Button>
          <Button onClick={() => void apply()} disabled={busy || count === 0 || blocked}>
            <SwapLabel
              labels={[t("mcp.import.submit", { count }), t("mcp.import.importing")]}
              on={phase === "importing"}
            />
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function origin(transport: McpTransportView): string {
  return transport.type === "stdio" ? transport.command : transport.url;
}

// ---------------------------------------------------------------------------
// Share
// ---------------------------------------------------------------------------

export function McpShareDialog({
  open,
  server,
  onClose,
}: {
  open: boolean;
  server: McpServerView | null;
  onClose: () => void;
}) {
  useOpenedOn(open, onClose);
  const hosts = useApp((state) => state.hosts);
  const localHost = useApp((state) => state.localHostId);
  const [machine, setMachine] = useState<HostId>("");
  const [allowed, setAllowed] = useState("");
  const [confirmTools, setConfirmTools] = useState("");
  const { t } = useTranslation(["dialogs", "common"]);
  const [confirmAll, setConfirmAll] = useState(false);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<"pickMachine" | "refused" | null>(null);

  const choices = useMemo(
    () =>
      Object.values(hosts)
        .filter((host) => host.host_id !== localHost && hostEnabled(host))
        .sort((left, right) => left.name.localeCompare(right.name)),
    [hosts, localHost],
  );

  useEffect(() => {
    if (!open) return;
    setMachine(choices[0]?.host_id ?? "");
    setAllowed("");
    setConfirmTools("");
    setConfirmAll(false);
    setProblem(null);
    setBusy(false);
  }, [open, choices]);

  const submit = async () => {
    if (!server) return;
    if (!machine) {
      setProblem("pickMachine");
      return;
    }
    const policy: McpSharePolicy = {
      allowed_tools: splitList(allowed).length > 0 ? splitList(allowed) : null,
      confirm_tools: splitList(confirmTools),
      confirm_all: confirmAll,
      allowed_devices: null,
    };
    setBusy(true);
    const ok = await shareMcpServer(server.name, machine, policy);
    setBusy(false);
    if (ok) onClose();
    else setProblem("refused");
  };

  return (
    <Dialog open={open} onOpenChange={(value) => (value ? undefined : onClose())}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>
            {server ? t("mcp.share.title", { name: server.name }) : t("mcp.share.titleFallback")}
          </DialogTitle>
          <DialogDescription>{t("mcp.share.description")}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <div className="grid gap-3">
            <fieldset className="flex flex-wrap gap-x-4 gap-y-1" disabled={busy}>
              <legend className="text-xs q-faint">{t("mcp.share.machine")}</legend>
              {choices.length === 0 ? (
                <span className="q-muted">{t("mcp.share.noMachine")}</span>
              ) : (
                choices.map((host) => (
                  <label
                    key={host.host_id}
                    className="inline-flex min-h-7 min-w-0 items-center gap-1.5 phone:min-h-9"
                  >
                    <input
                      type="radio"
                      name="mcp-share-machine"
                      checked={machine === host.host_id}
                      onChange={() => setMachine(host.host_id)}
                    />
                    <span className="wrap-anywhere">{host.name}</span>
                  </label>
                ))
              )}
            </fieldset>
            <div className="flex flex-col gap-1">
              <FieldLabel htmlFor="mcp-share-allowed" hint={t("mcp.share.allowedHint")}>
                {t("mcp.share.allowed")}
              </FieldLabel>
              <Input
                id="mcp-share-allowed"
                value={allowed}
                onChange={(event) => setAllowed(event.target.value)}
                placeholder={EXAMPLE_ALLOWED_TOOLS}
                spellCheck={false}
              />
            </div>
            <div className="flex flex-col gap-1">
              <FieldLabel htmlFor="mcp-share-confirm" hint={t("mcp.share.confirmHint")}>
                {t("mcp.share.confirm")}
              </FieldLabel>
              <Input
                id="mcp-share-confirm"
                value={confirmTools}
                onChange={(event) => setConfirmTools(event.target.value)}
                placeholder={EXAMPLE_CONFIRM_TOOLS}
                spellCheck={false}
              />
            </div>
            <label className="flex items-center gap-2 text-sm text-[var(--fg-2)]">
              <input
                type="checkbox"
                checked={confirmAll}
                onChange={(event) => setConfirmAll(event.target.checked)}
              />
              {t("mcp.share.confirmAll")}
            </label>
          </div>

          {problem ? (
            <div className="q-banner err">{t(`mcp.share.problems.${problem}`)}</div>
          ) : null}
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            {t("common:cancel")}
          </Button>
          <Button onClick={() => void submit()} disabled={busy || choices.length === 0}>
            <SwapLabel labels={[t("mcp.share.share"), t("mcp.share.sharing")]} on={busy} />
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

// ---------------------------------------------------------------------------
// Tools and test call
// ---------------------------------------------------------------------------

/** Discovery may start a server. Only mount after Test or View tools. */
export function McpTools({
  name,
  testing,
  onTest,
}: {
  name: string;
  testing: boolean;
  onTest: () => void;
}) {
  // Discovery and test results belong only to this opening. A late reply
  // from a previous configuration must never populate the new panel.
  const [tools, setTools] = useState<McpToolInfo[] | null>(null);
  const [tool, setTool] = useState("");
  const [args, setArgs] = useState("{}");
  const { t } = useTranslation(["dialogs", "common"]);
  const [result, setResult] = useState<McpTestCallResult | null>(null);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<"badJson" | "failed" | null>(null);

  useEffect(() => {
    void loadMcpTools(name).then(setTools);
  }, [name]);

  const call = async () => {
    if (!tool) return;
    let parsed: unknown;
    try {
      parsed = JSON.parse(args || "{}");
    } catch {
      setProblem("badJson");
      return;
    }
    setBusy(true);
    setProblem(null);
    const outcome = await testMcpTool(name, tool, parsed);
    setBusy(false);
    if (outcome) setResult(outcome);
    else setProblem("failed");
  };

  return (
    <section className="grid min-w-0 gap-2 py-2" aria-label={t("mcp.tools.title", { name })}>
      <div className="q-sec-h">
        <h2>{t("mcp.tools.heading")}</h2>
        <span className="aside">{t("mcp.tools.available", { count: tools?.length ?? 0 })}</span>
      </div>
      <p className="q-muted text-xs">{t("mcp.tools.description")}</p>
      <div className="q-list" style={{ maxHeight: 220, overflow: "auto" }}>
        {tools === null ? (
          <div role="status">{t("common:loading")}</div>
        ) : tools.length === 0 ? (
          <div className="q-li">
            <span className="q-faint">{t("mcp.tools.none")}</span>
          </div>
        ) : (
          tools.map((entry) => (
            <button
              key={entry.name}
              type="button"
              className="q-li w-full flex-wrap text-left hover:bg-hover aria-pressed:bg-sel"
              aria-pressed={tool === entry.tool}
              disabled={busy}
              onClick={() => {
                if (tool !== entry.tool) {
                  setArgs("{}");
                  setResult(null);
                  setProblem(null);
                }
                setTool(entry.tool);
                onTest();
              }}
            >
              <span className="q-mono" style={{ fontSize: 12 }}>
                {entry.tool}
              </span>
              <div className="grow">
                <div className="s">{entry.description ?? t("mcp.tools.noDescription")}</div>
              </div>
              {entry.read_only ? (
                <span className="q-badge ok">{t("mcp.tools.readOnly")}</span>
              ) : null}
            </button>
          ))
        )}
      </div>

      {testing ? (
        <>
          <div className="flex flex-col gap-1">
            <FieldLabel htmlFor="mcp-call-args" hint={t("mcp.tools.argsHint")}>
              {t("fields.arguments")}
            </FieldLabel>
            <Textarea
              id="mcp-call-args"
              value={args}
              onChange={(event) => setArgs(event.target.value)}
              spellCheck={false}
              className="min-h-[72px] font-mono text-xs"
            />
          </div>

          {result ? (
            <div className="q-code" style={{ padding: 10, whiteSpace: "pre-wrap", maxHeight: 200 }}>
              <span className={result.is_error ? "q-danger" : "q-ok"}>
                {result.is_error ? t("mcp.tools.toolError") : t("mcp.tools.ok")} ·{" "}
                {formatNumber(Number(result.duration_ms), { style: "unit", unit: "millisecond" })}
                {result.truncated ? ` · ${t("mcp.tools.truncated")}` : null}
              </span>
              {"\n"}
              {result.content || t("mcp.tools.noContent")}
            </div>
          ) : null}
          {problem ? (
            <div className="q-banner err">{t(`mcp.tools.problems.${problem}`)}</div>
          ) : null}
          <div className="flex justify-end">
            <Button
              onClick={() => void call()}
              disabled={busy || !tool || !tools?.some((entry) => entry.tool === tool)}
            >
              <SwapLabel labels={[t("mcp.tools.testCall"), t("mcp.tools.calling")]} on={busy} />
            </Button>
          </div>
        </>
      ) : null}
    </section>
  );
}

// ---------------------------------------------------------------------------
// Remove
// ---------------------------------------------------------------------------

export function McpRemoveDialog({
  open,
  server,
  onClose,
  onRemoved,
}: {
  open: boolean;
  server: McpServerView | null;
  onClose: () => void;
  onRemoved: () => void;
}) {
  useOpenedOn(open, onClose);
  const { t } = useTranslation(["dialogs", "common"]);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState(false);

  useEffect(() => {
    if (!open) return;
    setBusy(false);
    setProblem(false);
  }, [open]);

  const remove = async () => {
    if (!server) return;
    setBusy(true);
    const ok = await removeMcpServer(server.name);
    setBusy(false);
    if (ok) {
      onRemoved();
      onClose();
    } else {
      setProblem(true);
    }
  };

  return (
    <Dialog open={open} onOpenChange={(value) => (value ? undefined : onClose())}>
      <DialogContent size="sm">
        <DialogHeader>
          <DialogTitle>
            {server ? t("mcp.remove.title", { name: server.name }) : t("mcp.remove.titleFallback")}
          </DialogTitle>
          <DialogDescription>{t("mcp.remove.description")}</DialogDescription>
        </DialogHeader>
        {problem ? (
          <DialogBody>
            <div className="q-banner err">{t("mcp.remove.problem")}</div>
          </DialogBody>
        ) : null}
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            {t("common:cancel")}
          </Button>
          <Button variant="destructive" onClick={() => void remove()} disabled={busy || !server}>
            <SwapLabel labels={[t("mcp.remove.button"), t("removing")]} on={busy} />
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
