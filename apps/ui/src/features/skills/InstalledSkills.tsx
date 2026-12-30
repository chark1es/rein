import { ChevronRightIcon } from "lucide-react";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { TruncatedText } from "@/components/ui/tips";
import type { SkillSummary } from "@/gen";
import { useOpenedOn } from "@/hooks/use-opened-on";
import { formatList } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { fold } from "@/lib/palette";
import { pushToast } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { rowSource } from "./labels";
import { BulkErrors, checkStyle, NAME_LIMIT, toggleRows, useEscapeClears } from "./selection";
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

const resultKey = {
  enable: "skills.bulk.enabled",
  disable: "skills.bulk.disabled",
  remove: "skills.bulk.removed",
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
    <div className={cn("q-li q-skill-row", !on && "q-li-off", selected && "bg-sel")}>
      {selecting ? (
        <Checkbox
          className={checkStyle}
          disabled={busy}
          checked={selected}
          aria-label={t("skills.bulk.selectOne", { name: skill.name })}
          onCheckedChange={(_, { event }) =>
            onSelect(event instanceof MouseEvent && event.shiftKey)
          }
        />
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
      {isPhone ? null : <ChevronRightIcon className="q-icon s14 q-faint shrink-0" aria-hidden />}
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
  useOpenedOn(confirm, () => setConfirm(false));
  // Derive the retry selection from the report even if this page was away
  // when the daemon replied. Live rows below still decide what can be sent.
  const selected = report ? new Set(report.failures.map(({ id }) => id)) : picked;
  const query = fold(filter.trim());
  const visible = skills.filter(
    (row) => !query || fold(row.name).includes(query) || fold(row.description).includes(query),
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
    const next = toggleRows(
      visible.map((entry) => entry.id),
      chosen.map((entry) => entry.id),
      anchor.current,
      index,
      range,
    );
    pick([...next], row.id);
  }

  useEscapeClears(count > 0 || phoneSelect || !!report, picked, () => {
    if (!busy) clear();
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
          <Checkbox
            className={cn(checkStyle, "phone:my-3")}
            aria-label={t("skills.bulk.all")}
            disabled={busy || !visible.length}
            checked={count === 0 ? false : count === visible.length ? true : "indeterminate"}
            onCheckedChange={(checked) => pick(checked ? visible.map((row) => row.id) : [])}
          />
          <h2 className="grow text-base font-semibold" aria-live="polite">
            {busy
              ? t("common:saving")
              : count
                ? t("skills.bulk.selected", { count })
                : t("skills.installed.title")}
          </h2>
          {count || report || isPhone ? (
            <Button variant="ghost" disabled={busy} onClick={clear}>
              <SwapLabel
                labels={[t("common:cancel"), t("skills.bulk.clear")]}
                on={Boolean(count || report)}
              />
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
                {t("common:remove")}
              </Button>
            </div>
          ) : !isPhone ? (
            <span className="q-faint text-xs">{t("skills.installed.aside")}</span>
          ) : null}
          {isPhone ? null : field}
          {report ? (
            <BulkErrors
              summary={`${t(resultKey[report.action], { count: report.succeeded })} · ${t("skills.bulk.failed", { count: report.failures.length })}`}
              failures={report.failures}
            />
          ) : null}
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
          t("skills.bulk.removeBody", { names: formatList(names) }),
          t("dialogs:skills.details.removeBody"),
        ])}
        confirmLabel={t("common:remove")}
        onConfirm={() => void run("remove")}
      />
    </>
  );
}
