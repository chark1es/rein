/**
 * One profile's preferences as a file: what is set now, Export, and Import
 * with a preview. A picked file changes nothing until the person confirms it.
 */

import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import type { ServerBrowserProfile } from "@/gen";
import {
  downloadProfileFile,
  type FilePrefs,
  filePrefsOf,
  type ProfileFileProblem,
  readProfileFile,
  sameFilePrefs,
} from "./profileFile";

export function ProfileFilePanel({
  profile,
  editable,
  onImport,
  onClose,
}: {
  profile: ServerBrowserProfile;
  /** Whether this device may change the profile. Export works either way. */
  editable: boolean;
  /** Saves the preferences; resolves to whether they were saved. */
  onImport: (prefs: FilePrefs) => Promise<boolean>;
  onClose: () => void;
}) {
  const { t } = useTranslation(["browser", "common"]);
  const { name, prefs } = profile;
  const [picked, setPicked] = useState<FilePrefs | null>(null);
  const [problem, setProblem] = useState<ProfileFileProblem | "exportFailed" | null>(null);
  const [saving, setSaving] = useState(false);
  const picker = useRef<HTMLInputElement | null>(null);
  /** Counts picks: a slow read of an earlier file is dropped. */
  const reads = useRef(0);
  useEffect(
    () => () => {
      reads.current += 1;
    },
    [],
  );

  const now = filePrefsOf(prefs);
  const same = picked !== null && sameFilePrefs(now, picked);

  const read = async (file: File) => {
    reads.current += 1;
    const mine = reads.current;
    setPicked(null);
    setProblem(null);
    const result = await readProfileFile(file);
    if (mine !== reads.current) return;
    if (result.ok) setPicked(result.prefs);
    else setProblem(result.problem);
  };
  const save = () => {
    setProblem(null);
    try {
      downloadProfileFile(prefs);
    } catch {
      setProblem("exportFailed");
    }
  };
  const confirm = async () => {
    if (!picked) return;
    setSaving(true);
    const saved = await onImport(picked);
    setSaving(false);
    // What the daemon refused is said below the profiles; the preview stays.
    if (saved) onClose();
  };

  const own = t("server.settings.file.own");
  const rows = [
    {
      key: "appearance",
      label: t("server.settings.appearance"),
      now: t(`server.settings.schemes.${now.appearance}`),
      next: picked ? t(`server.settings.schemes.${picked.appearance}`) : null,
    },
    {
      key: "language",
      label: t("server.settings.language"),
      now: now.language ?? own,
      next: picked ? (picked.language ?? own) : null,
    },
    {
      key: "timeZone",
      label: t("server.settings.timeZone"),
      now: now.time_zone ?? own,
      next: picked ? (picked.time_zone ?? own) : null,
    },
  ];

  return (
    <fieldset
      className="m-0 min-w-0 border-0 px-4 pt-0 pb-4 text-xs"
      aria-label={t("server.settings.file.open", { name })}
    >
      <p className="mt-0 mb-2 max-w-[36rem]">{t("server.settings.file.hint")}</p>
      <table className="w-full max-w-[36rem] text-start">
        <thead>
          <tr>
            <th className="py-1 pe-3 text-start font-medium" scope="col">
              {t("server.settings.file.setting")}
            </th>
            <th className="py-1 pe-3 text-start font-medium" scope="col">
              {t("server.settings.file.now")}
            </th>
            {picked ? (
              <th className="py-1 text-start font-medium" scope="col">
                {t("server.settings.file.after")}
              </th>
            ) : null}
          </tr>
        </thead>
        <tbody>
          {rows.map((row) => (
            <tr key={row.key}>
              <th className="py-1 pe-3 text-start font-normal" scope="row">
                {row.label}
              </th>
              <td className="py-1 pe-3 break-words">{row.now}</td>
              {row.next === null ? null : row.next === row.now ? (
                <td className="py-1 break-words">{row.next}</td>
              ) : (
                <td className="py-1 font-medium break-words">{row.next}</td>
              )}
            </tr>
          ))}
        </tbody>
      </table>
      <p className="my-2 max-w-[36rem]" role="status">
        {picked
          ? same
            ? t("server.settings.file.same", { name })
            : t("server.settings.file.ask", { name })
          : null}
      </p>
      {problem ? (
        <p className="q-danger my-2 max-w-[36rem]" role="alert">
          {t(`server.settings.file.problems.${problem}`)}
        </p>
      ) : null}
      <div className="mt-2 flex flex-wrap items-center gap-2">
        {picked && !same ? (
          <>
            <Button size="sm" disabled={!editable || saving} onClick={() => void confirm()}>
              {t("server.settings.file.confirm")}
            </Button>
            <Button variant="ghost" size="sm" disabled={saving} onClick={() => setPicked(null)}>
              {t("common:cancel")}
            </Button>
          </>
        ) : (
          <>
            <Button variant="secondary" size="sm" onClick={save}>
              {t("server.settings.file.export")}
            </Button>
            <Button
              variant="secondary"
              size="sm"
              disabled={!editable}
              onClick={() => picker.current?.click()}
            >
              {t("server.settings.file.import")}
            </Button>
            <Button variant="ghost" size="sm" onClick={onClose}>
              {t("common:close")}
            </Button>
          </>
        )}
        <input
          ref={picker}
          type="file"
          hidden
          accept=".json,application/json"
          disabled={!editable}
          aria-label={t("server.settings.file.import")}
          onChange={(event) => {
            const file = event.currentTarget.files?.[0];
            event.currentTarget.value = "";
            if (file) void read(file);
          }}
        />
      </div>
    </fieldset>
  );
}
