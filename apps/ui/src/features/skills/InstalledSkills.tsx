import { ChevronRightIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { TruncatedText } from "@/components/ui/tooltip";
import type { SkillSummary } from "@/gen";
import { errorWords } from "@/lib/client/errors";
import { formatList } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { pushToast } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { rowSource } from "./labels";
import {
  changeSkills,
  clearSkillReport,
  isSkillOn,
  type SkillAction,
  type SkillChangeResult,
  setSkillOn,
  skillNeedsAttention,
  useSkills,
} from "./store";

const checkTarget =
  "flex shrink-0 items-center justify-center size-7 -mx-1.5 phone:size-11 phone:-mx-2";
const checkStyle =
  "size-4 phone:size-5 accent-[var(--accent)] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring";
const NAME_LIMIT = 5;
const resultKey = {
  enable: "skills.bulk.enabled",
  disable: "skills.bulk.disabled",
  delete: "skills.bulk.deleted",
} as const;

function SkillRow({
  skill,
  isPhone,
  onOpen,
  selecting,
  selected,
  busy,
  onSelect,
}: {
  skill: SkillSummary;
  isPhone: boolean;
  onOpen: () => void;
  selecting: boolean;
  selected: boolean;
  busy: boolean;
  onSelect: (range: boolean) => void;
}) {
  const { t } = useTranslation(["library", "common"]);
  const inventory = useSkills((state) => state.inventory);
  const pending = useSkills((state) => Boolean(state.pending[`${skill.id}:on`]));
  const on = isSkillOn(skill);
  const attention = skillNeedsAttention(skill, inventory);
  const picking = isPhone && selecting;
  return (
    <div className={cn("q-li q-skill-row", !on && "q-li-off", selected && "-mx-2 bg-sel px-2!")}>
      {selecting ? (
        <label className={checkTarget}>
          <input
            type="checkbox"
            className={checkStyle}
            disabled={busy}
            checked={selected}
            aria-label={t("skills.bulk.selectOne", { name: skill.name })}
            onChange={(event) => onSelect((event.nativeEvent as MouseEvent).shiftKey)}
          />
        </label>
      ) : null}
      <button
        type="button"
        className="grow min-w-0 text-left"
        disabled={busy}
        aria-pressed={picking ? selected : undefined}
        onClick={picking ? () => onSelect(false) : onOpen}
      >
        <div className="t flex min-w-0 items-center gap-2">
          <span className="truncate">{skill.name}</span>
          {attention ? (
            <span
              className="q-skill-drift"
              role="img"
              aria-label={t("skills.row.attention")}
              title={t("skills.row.attention")}
            />
          ) : null}
        </div>
        {skill.description ? (
          <TruncatedText className="q-skill-desc">{skill.description}</TruncatedText>
        ) : null}
        <div className="q-skill-src">{rowSource(skill, t)}</div>
      </button>
      {picking ? (
        <span className="q-muted text-xs">{on ? t("common:on") : t("common:off")}</span>
      ) : (
        <Switch
          checked={on}
          disabled={pending || busy}
          aria-label={t("skills.row.toggle", { name: skill.name })}
          onCheckedChange={(next) => void setSkillOn(skill.id, next)}
        />
      )}
      {isPhone ? null : <ChevronRightIcon className="q-icon s14 q-faint q-li-chev" aria-hidden />}
    </div>
  );
}

function ChangeErrors({ result }: { result: SkillChangeResult }) {
  const { t } = useTranslation("library");
  return (
    <div
      role="alert"
      className="q-banner err max-h-40 w-full items-start! overflow-auto wrap-anywhere mx-0!"
    >
      <div>
        <strong>
          {t(resultKey[result.action], { count: result.succeeded })} ·{" "}
          {t("skills.bulk.failed", { count: result.failures.length })}
        </strong>
        <ul>
          {result.failures.map(({ id, name, error }) => {
            const { message, hint } = errorWords(error);
            return (
              <li key={id}>
                {t("skills.bulk.reason", { name, reason: joinSentences([message, hint]) })}
              </li>
            );
          })}
        </ul>
      </div>
    </div>
  );
}

export function InstalledSkills({
  skills,
  report,
  isPhone,
  onOpen,
}: {
  skills: SkillSummary[];
  report: SkillChangeResult | undefined;
  isPhone: boolean;
  onOpen: (id: string) => void;
}) {
  const { t } = useTranslation(["library", "common", "dialogs"]);
  const busy = useSkills((state) => state.bulkBusy);
  const pending = useSkills((state) => Object.keys(state.pending).length > 0);
  const [filter, setFilter] = useState("");
  const [phoneSelect, setPhoneSelect] = useState(false);
  const [picked, setPicked] = useState(() => new Set<string>());
  const anchor = useRef<string | null>(null);
  const [confirm, setConfirm] = useState(false);
  // Derive the retry selection from the report even if this page was away
  // when the daemon replied. Live rows below still decide what can be sent.
  const selected = report ? new Set(report.failures.map(({ id }) => id)) : picked;
  const query = filter.trim().toLowerCase();
  const visible = skills.filter(
    (row) =>
      !query ||
      row.name.toLowerCase().includes(query) ||
      row.description.toLowerCase().includes(query),
  );
  // Derive every action from the live filtered rows, including while a
  // confirmation is open. A sync can remove a row or change a description.
  const chosen = visible.filter((row) => selected.has(row.id));
  const count = chosen.length;
  const selecting = !isPhone || phoneSelect || count > 0 || !!report;

  function pick(ids: string[], last: string | null = null) {
    anchor.current = last;
    setPicked(new Set(ids));
    clearSkillReport();
    setConfirm(false);
  }

  function clear() {
    pick([]);
    setPhoneSelect(false);
  }

  function toggle(index: number, range: boolean) {
    const row = visible[index];
    if (!row) return;
    const from = range ? visible.findIndex((entry) => entry.id === anchor.current) : -1;
    const start = from < 0 ? index : from;
    const next = new Set(chosen.map((entry) => entry.id));
    const add = !next.has(row.id);
    for (const entry of visible.slice(Math.min(start, index), Math.max(start, index) + 1)) {
      if (add) next.add(entry.id);
      else next.delete(entry.id);
    }
    pick([...next], row.id);
  }

  useEffect(() => {
    if (!count && !phoneSelect && !report) return;
    // Settings handles Escape on window. Let any overlaid dialog go first.
    function onEscape(event: KeyboardEvent) {
      if (
        event.key !== "Escape" ||
        event.defaultPrevented ||
        event.isComposing ||
        event.metaKey ||
        event.ctrlKey
      )
        return;
      if (document.querySelector("[role=dialog], [role=alertdialog], [role=menu], [role=listbox]"))
        return;
      event.preventDefault();
      if (!busy) clear();
    }
    document.addEventListener("keydown", onEscape);
    return () => document.removeEventListener("keydown", onEscape);
  });

  async function run(action: SkillAction) {
    const result = await changeSkills(
      action,
      chosen.map((skill) => skill.id),
    );
    if (!result) return;
    anchor.current = null;
    setPicked(new Set());
    if (!result.failures.length) {
      setPhoneSelect(false);
      pushToast({ title: t(resultKey[action], { count: result.succeeded }) });
    }
  }

  const names = chosen.slice(0, NAME_LIMIT).map((row) => row.name);
  if (count > NAME_LIMIT) names.push(t("skills.bulk.more", { count: count - NAME_LIMIT }));
  const field = (
    <Input
      type="search"
      className="max-w-52 phone:max-w-none phone:flex-1"
      aria-label={t("skills.bulk.filter")}
      placeholder={t("skills.bulk.filter")}
      value={filter}
      disabled={busy}
      onChange={(event) => {
        setFilter(event.target.value);
        pick([]);
      }}
    />
  );
  return (
    <>
      {isPhone ? (
        <div className="mb-2 flex items-center gap-2">
          {field}
          {!selecting ? (
            <Button
              variant="ghost"
              className="h-11 text-accent-tx"
              disabled={!visible.length || busy}
              onClick={() => setPhoneSelect(true)}
            >
              {t("skills.bulk.select")}
            </Button>
          ) : null}
        </div>
      ) : null}
      {selecting ? (
        <div className="sticky top-0 z-10 flex flex-wrap items-center gap-x-3 gap-y-1 bg-background py-2 phone:py-1">
          <label className={checkTarget}>
            <input
              type="checkbox"
              className={checkStyle}
              aria-label={t("skills.bulk.all")}
              disabled={busy || !visible.length}
              ref={(node) => {
                if (node) node.indeterminate = count > 0 && count < visible.length;
              }}
              checked={count > 0 && count === visible.length}
              onChange={(event) => pick(event.target.checked ? visible.map((row) => row.id) : [])}
            />
          </label>
          <h2 className="grow text-base font-semibold" aria-live="polite">
            {busy
              ? t("common:saving")
              : count
                ? t("skills.bulk.selected", { count })
                : t("skills.installed.title")}
          </h2>
          {count || report || isPhone ? (
            <Button variant="ghost" disabled={busy} onClick={clear}>
              {count || report ? t("skills.bulk.clear") : t("common:cancel")}
            </Button>
          ) : null}
          {count ? (
            <div className="flex flex-wrap items-center gap-2 phone:basis-full phone:pb-2 phone:[&>button]:flex-1">
              <Button
                variant="secondary"
                disabled={busy || pending}
                onClick={() => void run("enable")}
              >
                {t("skills.bulk.enable")}
              </Button>
              <Button
                variant="secondary"
                disabled={busy || pending}
                onClick={() => void run("disable")}
              >
                {t("skills.bulk.disable")}
              </Button>
              <Button
                variant="destructive"
                disabled={busy || pending}
                onClick={() => setConfirm(true)}
              >
                {t("common:delete")}
              </Button>
            </div>
          ) : !isPhone ? (
            <span className="q-faint text-xs">{t("skills.installed.aside")}</span>
          ) : null}
          {isPhone ? null : field}
          {report ? <ChangeErrors result={report} /> : null}
        </div>
      ) : null}
      <div className="q-list" aria-busy={busy}>
        {visible.length === 0 ? <p className="q-muted py-4">{t("skills.bulk.noMatch")}</p> : null}
        {visible.map((skill, index) => (
          <SkillRow
            key={skill.id}
            skill={skill}
            isPhone={isPhone}
            selecting={selecting}
            selected={selected.has(skill.id)}
            busy={busy}
            onSelect={(range) => toggle(index, range)}
            onOpen={() => onOpen(skill.id)}
          />
        ))}
      </div>
      <ConfirmDialog
        open={confirm && count > 0}
        onOpenChange={setConfirm}
        title={t("skills.bulk.confirm", { count })}
        description={joinSentences([
          t("skills.bulk.deleteBody", { names: formatList(names) }),
          t("dialogs:skills.details.removeBody"),
        ])}
        confirmLabel={t("common:delete")}
        onConfirm={() => void run("delete")}
      />
    </>
  );
}
