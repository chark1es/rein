/**
 * Settings → Notifications → Phone widgets (ADR-260): what agents keep for
 * the phone's home screen on every connected computer, each with Remove. An
 * agent writes the content; a person only looks, opens its thread or removes
 * it. Off the phone the group shows only when there is a widget.
 */

import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { clientSource, errorWords, toProtoError } from "@/lib/client/errors";
import { absoluteDateTime } from "@/lib/format";
import { openThread, useApp } from "@/lib/store/appStore";
import { type MachineKey, scopedThreadId } from "@/lib/store/machines";
import { homeWidgetsAvailable } from "./native";
import { followHomeWidgets, removeHomeWidget, useHomeWidgets } from "./store";

export function HomeWidgetsSettings() {
  const { t } = useTranslation(["settings"]);
  const heard = useHomeWidgets();
  const machines = useApp((state) => state.machines);
  const [phone, setPhone] = useState(false);
  const [removing, setRemoving] = useState<ReadonlySet<string>>(new Set());
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    followHomeWidgets();
    let live = true;
    void homeWidgetsAvailable().then((available) => {
      if (live) setPhone(available);
    });
    return () => {
      live = false;
    };
  }, []);

  const rows = Object.entries(heard).flatMap(([machine, entry]) =>
    entry.widgets.map((widget) => ({ machine, widget })),
  );
  if (!phone && rows.length === 0) return null;

  const remove = async (machine: MachineKey, id: string) => {
    setError(null);
    setRemoving((ids) => new Set(ids).add(id));
    try {
      await removeHomeWidget(machine, id);
    } catch (cause) {
      // By what failed, not by looking the computer up: a daemon's refusal is
      // shown as sent, also while no computer is in front.
      const proto = toProtoError(cause);
      const kind = clientSource(proto)?.kind;
      setError(
        kind === "notConnected" || kind === "stopped"
          ? t("homeWidgets.offline")
          : errorWords(proto).message,
      );
    } finally {
      setRemoving((ids) => new Set([...ids].filter((other) => other !== id)));
    }
  };

  return (
    <div className="q-group">
      <h2>{t("homeWidgets.title")}</h2>
      <p className="q-field-note">
        {t(rows.length === 0 ? "homeWidgets.empty" : "homeWidgets.lead")}
      </p>
      {rows.map(({ machine, widget }) => (
        <div className="q-field" key={widget.id}>
          <div className="lab">
            <button
              type="button"
              className="q-link t"
              onClick={() => openThread(scopedThreadId(machine, widget.thread_id))}
            >
              {widget.title}
            </button>
            <div className="s">
              {[
                machines[machine]?.name,
                widget.value ?? widget.detail,
                absoluteDateTime(widget.updated_at),
              ]
                .filter(Boolean)
                .join(" · ")}
            </div>
          </div>
          <div className="ctl">
            <button
              type="button"
              className="q-btn secondary"
              aria-label={t("homeWidgets.removeNamed", { title: widget.title })}
              disabled={removing.has(widget.id)}
              onClick={() => void remove(machine, widget.id)}
            >
              {t("homeWidgets.remove")}
            </button>
          </div>
        </div>
      ))}
      {error ? (
        <p className="q-field-note" role="alert" style={{ color: "var(--danger)" }}>
          {error}
        </p>
      ) : null}
    </div>
  );
}
