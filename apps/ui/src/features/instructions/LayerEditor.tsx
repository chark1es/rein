import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import type {
  InstructionLayer,
  InstructionLayerRef,
  InstructionRefusal,
  InstructionRevision,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { formatDateTime, formatList, formatNumber } from "@/lib/i18n";
import { pushToast } from "@/lib/toast";
import { cn } from "@/lib/utils";

import { LayerDraft } from "./LayerDraft";
import {
  externalEditor,
  firstLine,
  LAYER_MAX_BYTES,
  layerBytes,
  layerHistory,
  readLayer,
  saveLayer,
} from "./store";

/**
 * One instruction layer's editor: the text, its size against the limit,
 * Save with the revision it started from, a stale-save callout, history and
 * (on the desktop) "Open in my editor".
 */
export function LayerEditor({
  client,
  layer,
  project,
  label,
  placeholder,
  editable,
}: {
  client: ReinClient;
  layer: InstructionLayerRef;
  /** A project layer, which has the inherit switch. */
  project: boolean;
  label: string;
  placeholder: string;
  editable: boolean;
}) {
  const { t } = useTranslation(["instructions", "common"]);
  const [stored, setStored] = useState<InstructionLayer | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [draft, setDraft] = useState("");
  const [inherit, setInherit] = useState(true);
  const [saving, setSaving] = useState(false);
  const [stale, setStale] = useState<InstructionLayer | null>(null);
  const [refusal, setRefusal] = useState<InstructionRefusal | null>(null);
  const [history, setHistory] = useState<InstructionRevision[] | null>(null);
  const [editingPath, setEditingPath] = useState<string | null>(null);
  const layerKey = JSON.stringify(layer);

  const adopt = useCallback((next: InstructionLayer) => {
    setStored(next);
    setDraft(next.body);
    setInherit(next.inherit_global);
    setStale(null);
    setRefusal(null);
  }, []);

  // biome-ignore lint/correctness/useExhaustiveDependencies: `layerKey` names the layer
  useEffect(() => {
    let live = true;
    setStored(null);
    setHistory(null);
    setLoadError(null);
    readLayer(client, layer)
      .then((next) => live && adopt(next))
      .catch((error) => live && setLoadError(errorWords(toProtoError(error)).message));
    return () => {
      live = false;
    };
  }, [client, layerKey, adopt]);

  // Writes go to the project the editor read, never to whatever the folder
  // resolves to by the time Save is pressed (a checkout replaced at the same
  // path is another project).
  const target: InstructionLayerRef = stored?.project
    ? { kind: "project", project_id: stored.project.project_id }
    : layer;

  const bytes = layerBytes(draft);
  const over = bytes > LAYER_MAX_BYTES;
  const changed =
    stored !== null &&
    (draft.trim() !== stored.body || (project && inherit !== stored.inherit_global));

  const save = async (baseRevision: number) => {
    setSaving(true);
    setRefusal(null);
    try {
      const outcome = await saveLayer(
        client,
        target,
        draft,
        project ? inherit : null,
        baseRevision,
      );
      if (outcome.outcome === "saved") {
        adopt(outcome.layer);
        setEditingPath(null);
        setHistory(null);
        pushToast({ title: t("editor.saved"), variant: "success" });
      } else if (outcome.outcome === "stale") {
        setStale(outcome.current);
      } else {
        setRefusal(outcome.refusal);
      }
    } catch (error) {
      pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" });
    } finally {
      setSaving(false);
    }
  };

  // A merged project (ADR-247): on the head, the layers of the projects
  // merged into it, newest first (its own wins, else the newest of these);
  // on one of those projects, the head whose instructions apply instead.
  // Merging appends their text here and clears theirs.
  const merged = stored?.merged_layers ?? [];
  const mergedInto = stored?.merged_into ?? null;
  const mergeLayers = async () => {
    if (!stored || merged.length === 0) return;
    setSaving(true);
    setRefusal(null);
    try {
      const text = [draft.trim(), ...merged.map((other) => other.body)]
        .filter((part) => part.length > 0)
        .join("\n\n");
      const outcome = await saveLayer(
        client,
        target,
        text,
        project ? inherit : null,
        stored.revision,
      );
      if (outcome.outcome !== "saved") {
        if (outcome.outcome === "stale") setStale(outcome.current);
        else setRefusal(outcome.refusal);
        return;
      }
      // Clear the others, each at the revision whose text was merged. One
      // that changed meanwhile holds text that was not merged: it is kept
      // and named, never cleared at its newer revision.
      const kept: string[] = [];
      for (const other of merged) {
        const ref: InstructionLayerRef = { kind: "project", project_id: other.project.project_id };
        const cleared = await saveLayer(client, ref, "", null, other.revision);
        if (cleared.outcome !== "saved") kept.push(other.project.name);
      }
      adopt(await readLayer(client, target));
      setHistory(null);
      pushToast(
        kept.length > 0
          ? { title: t("editor.notCleared", { names: formatList(kept) }), variant: "error" }
          : { title: t("editor.mergedLayers"), variant: "success" },
      );
    } catch (error) {
      pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" });
    } finally {
      setSaving(false);
    }
  };

  const toggleHistory = async () => {
    if (history) {
      setHistory(null);
      return;
    }
    try {
      setHistory(await layerHistory(client, layer));
    } catch (error) {
      pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" });
    }
  };

  const editor = externalEditor();
  // The private copy goes when the editor does: on unmount and after a save.
  useEffect(() => {
    if (!editingPath) return;
    return () => {
      void externalEditor()
        ?.close(editingPath)
        .catch(() => undefined);
    };
  }, [editingPath]);
  const openInEditor = async () => {
    if (!editor) return;
    try {
      setEditingPath(await editor.open(draft));
    } catch (error) {
      pushToast({ title: String(error), variant: "error" });
    }
  };
  const applyFromEditor = async () => {
    if (!editor || !editingPath) return;
    try {
      setDraft(await editor.read(editingPath));
    } catch (error) {
      pushToast({ title: String(error), variant: "error" });
    }
  };
  const stopEditing = () => setEditingPath(null);

  if (loadError) {
    return (
      <p className="q-ins-note err" role="alert">
        {t("editor.loadFailed")} {loadError}
      </p>
    );
  }
  const disabled = !editable || stored === null || saving;

  return (
    <div className="q-ins-editor">
      {project ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("project.inherit")}</div>
            <div className="s">{t("project.inheritHint")}</div>
          </div>
          <div className="ctl">
            <Switch
              checked={!inherit}
              aria-label={t("project.inherit")}
              disabled={disabled}
              onCheckedChange={() => setInherit(!inherit)}
            />
          </div>
        </div>
      ) : null}
      {mergedInto ? (
        <div className="q-ins-note" role="status">
          {t("editor.mergedInto", { head: mergedInto.name })}
        </div>
      ) : merged.length > 0 && stored ? (
        <div className="q-ins-note" role="status">
          <span>
            {stored.body
              ? t("editor.twoLayers", {
                  names: formatList(merged.map((other) => other.project.name)),
                })
              : merged.length === 1
                ? t("editor.emptyHead", { applied: merged[0]?.project.name ?? "" })
                : t("editor.emptyHeadMore", {
                    applied: merged[0]?.project.name ?? "",
                    others: formatList(merged.slice(1).map((other) => other.project.name)),
                  })}
          </span>{" "}
          {editable ? (
            <Button
              size="sm"
              variant="secondary"
              disabled={disabled}
              onClick={() => void mergeLayers()}
            >
              {t("editor.mergeLayers")}
            </Button>
          ) : null}
        </div>
      ) : null}
      <Textarea
        aria-label={label}
        placeholder={placeholder}
        value={draft}
        disabled={disabled}
        rows={7}
        spellCheck={false}
        onChange={(event) => setDraft(event.currentTarget.value)}
      />
      <div className="q-ins-meta">
        <span className={cn("count", over && "over")}>
          {t("editor.bytes", {
            used: formatNumber(bytes),
            limit: formatNumber(LAYER_MAX_BYTES),
          })}
        </span>
        <span className="grow" />
        {editor ? (
          editingPath ? (
            <>
              <Button size="sm" variant="ghost" onClick={stopEditing}>
                {t("editor.stopEditing")}
              </Button>
              <Button size="sm" variant="secondary" onClick={() => void applyFromEditor()}>
                {t("editor.apply")}
              </Button>
            </>
          ) : (
            <Button
              size="sm"
              variant="ghost"
              disabled={disabled}
              onClick={() => void openInEditor()}
            >
              {t("editor.openEditor")}
            </Button>
          )
        ) : null}
        <Button
          size="sm"
          variant="ghost"
          disabled={stored === null}
          aria-expanded={history !== null}
          onClick={() => void toggleHistory()}
        >
          {t("editor.history")}
        </Button>
        {changed ? (
          <Button
            size="sm"
            variant="ghost"
            disabled={saving}
            onClick={() => stored && adopt(stored)}
          >
            {t("editor.discard")}
          </Button>
        ) : null}
        <Button
          size="sm"
          disabled={disabled || !changed || over}
          aria-busy={saving || undefined}
          onClick={() => stored && void save(stored.revision)}
        >
          {t("editor.save")}
        </Button>
      </div>
      {editingPath ? <p className="q-ins-note">{t("editor.editing")}</p> : null}
      {over ? (
        <p className="q-ins-note err">
          {t("editor.tooLarge", { limit: formatNumber(LAYER_MAX_BYTES) })}
        </p>
      ) : null}
      {refusal ? (
        <p className="q-ins-note err" role="alert">
          <RefusalText refusal={refusal} />
        </p>
      ) : null}
      <LayerDraft
        client={client}
        layer={layer}
        current={stored}
        onChanged={(next) => {
          adopt(next);
          setHistory(null);
        }}
        onStale={(next) => setStale(next)}
        refusalText={(next) => <RefusalText refusal={next} />}
      />
      {stale ? (
        <div className="q-ins-callout" role="alert">
          <span className="ttl">{t("stale.title")}</span>
          <span>{t("stale.body")}</span>
          <div className="acts">
            <Button size="sm" variant="secondary" onClick={() => adopt(stale)}>
              {t("stale.load")}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              disabled={saving}
              onClick={() => void save(stale.revision)}
            >
              {t("stale.overwrite")}
            </Button>
          </div>
        </div>
      ) : null}
      {history ? (
        history.length === 0 ? (
          <p className="q-ins-note">{t("editor.historyEmpty")}</p>
        ) : (
          <ul className="q-ins-history">
            {history.map((revision) => (
              <li key={revision.revision}>
                <div className="txt">
                  <div className="when">
                    {t("editor.historyEntry", {
                      revision: formatNumber(revision.revision),
                      when: formatDateTime(revision.at),
                    })}
                  </div>
                  <div className="first">
                    {firstLine(revision.body) || t("editor.historyEmptyText")}
                  </div>
                </div>
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={disabled}
                  onClick={() => {
                    setDraft(revision.body);
                    if (project) setInherit(revision.inherit_global);
                  }}
                >
                  {t("editor.historyUse")}
                </Button>
              </li>
            ))}
          </ul>
        )
      ) : null}
    </div>
  );
}

/** Why a save was refused, naming a secret's kind and never its value. */
export function RefusalText({ refusal }: { refusal: InstructionRefusal }) {
  const { t } = useTranslation("instructions");
  switch (refusal.reason) {
    case "layer_too_large":
    case "total_too_large":
      return t(`refused.${refusal.reason}`, {
        bytes: formatNumber(refusal.bytes),
        limit: formatNumber(refusal.limit),
      });
    case "secret":
      return t("refused.secret", { kind: t(`secret.${refusal.kind}`) });
    case "project_unresolved":
      return t("refused.project_unresolved");
  }
}
