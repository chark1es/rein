import { Layers2Icon, PlusIcon } from "lucide-react";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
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
import { fold } from "@/lib/palette";
import { useApp } from "@/lib/store/appStore";
import {
  asGroup,
  cleanGroupName,
  groupForName,
  listedGroups,
  type MergedGroup,
  unarchivedMembers,
} from "@/lib/threadGroups";
import {
  closeGroupDialog,
  closeSavedDialog,
  type GroupDialog,
  useGroupDialog,
} from "./groupDialogs";
import {
  groupOfRow,
  makeGroup,
  renameThreadGroup,
  setThreadsGroup,
  unpinThreadGroup,
  useThreadGroups,
} from "./groups";

/** Mounted once by the shell, beside the other thread dialogs (ADR-145). */
export function ThreadGroupDialogs() {
  const dialog = useGroupDialog();
  const groups = useThreadGroups();
  if (!dialog) return null;
  if (dialog.kind === "assign") {
    return (
      <AssignForm
        key={dialog.ids.join("\u0000")}
        dialog={dialog}
        ids={dialog.ids}
        groups={groups}
      />
    );
  }
  const group = groups.get(dialog.groupId);
  if (!group) return null;
  if (dialog.kind === "unpin") return <UnpinGroupConfirm key={group.id} group={group} />;
  return <RenameForm key={group.id} dialog={dialog} group={group} />;
}

/**
 * **Unpin group** with "Confirm before unpinning" on: one question for the
 * whole group, as one thread's unpin asks. Cancel changes nothing.
 */
function UnpinGroupConfirm({ group }: { group: MergedGroup }) {
  const { t } = useTranslation(["sidebar", "dialogs"]);
  return (
    <ConfirmDialog
      open
      tone="default"
      title={t("dialogs:groups.unpinConfirm.title", { name: group.name })}
      description={t("dialogs:groups.unpinConfirm.body")}
      confirmLabel={t("groups.unpin")}
      onOpenChange={(open) => {
        if (!open) closeGroupDialog();
      }}
      onConfirm={() => {
        void unpinThreadGroup(group);
      }}
    />
  );
}

/**
 * **Add to group…** / **Move to group…** (T3): pick a listed group, or type
 * a name and create one. A group whose threads are all settled is not
 * listed, so typing its name makes a separate group.
 */
function AssignForm({
  dialog,
  ids,
  groups,
}: {
  dialog: GroupDialog;
  ids: string[];
  groups: Map<string, MergedGroup>;
}) {
  const { t } = useTranslation(["sidebar", "dialogs", "common"]);
  const own = useApp((state) => ids.map((id) => groupOfRow(id, state)).join("\u0000"));
  const current = new Set(own.split("\u0000").filter(Boolean));
  const moving = current.size > 0;
  const [query, setQuery] = useState("");
  const [busy, setBusy] = useState(false);
  const listed = useMemo(() => listedGroups(groups), [groups]);
  // A thread's own group is where it already is; every thread in one group
  // is not offered that group again.
  const offered = listed.filter((group) => !(current.size === 1 && current.has(group.id)));
  const needle = fold(query.trim());
  const shown = needle ? offered.filter((group) => fold(group.name).includes(needle)) : offered;
  const name = cleanGroupName(query);
  const exact = name ? groupForName(name, offered) : null;

  const join = async (group: MergedGroup | null) => {
    if (busy) return;
    const target = group ? asGroup(group) : name ? makeGroup(name) : null;
    if (!target) return;
    setBusy(true);
    const ok = await setThreadsGroup(ids, target);
    setBusy(false);
    if (ok) closeSavedDialog(dialog);
  };

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) closeGroupDialog();
      }}
    >
      <DialogContent size="sm">
        <form
          className="contents"
          onSubmit={(event) => {
            event.preventDefault();
            void join(exact);
          }}
        >
          <DialogHeader>
            <DialogTitle>
              {moving ? t("dialogs:groups.dialog.moveTitle") : t("groups.dialog.addTitle")}
            </DialogTitle>
            <DialogDescription>{t("dialogs:groups.dialog.description")}</DialogDescription>
          </DialogHeader>
          <DialogBody className="gap-2">
            <Input
              aria-label={t("dialogs:groups.dialog.search")}
              placeholder={t("dialogs:groups.dialog.placeholder")}
              value={query}
              autoFocus
              maxLength={160}
              disabled={busy}
              onChange={(event) => setQuery(event.currentTarget.value)}
            />
            {shown.length > 0 ? (
              <div
                className="q-tg-pick"
                role="listbox"
                aria-label={t("dialogs:groups.dialog.search")}
              >
                {shown.map((group) => (
                  <button
                    key={group.id}
                    type="button"
                    role="option"
                    aria-selected={exact?.id === group.id}
                    className="q-tg-pick-row"
                    disabled={busy}
                    onClick={() => void join(group)}
                  >
                    <Layers2Icon className="q-icon s14 q-tg-ic" strokeWidth={1.5} aria-hidden />
                    <span className="q-tg-pick-nm">{group.name}</span>
                    <span className="q-tg-ct q-num">
                      {t("groups.count", { count: unarchivedMembers(group).length })}
                    </span>
                  </button>
                ))}
              </div>
            ) : (
              <p className="q-field-note m-0">
                {offered.length === 0
                  ? t("dialogs:groups.dialog.none")
                  : t("dialogs:groups.dialog.noMatch")}
              </p>
            )}
            {name && !exact ? (
              <button
                type="button"
                className="q-tg-pick-row q-tg-create"
                disabled={busy}
                onClick={() => void join(null)}
              >
                <PlusIcon className="q-icon s14 q-tg-ic" strokeWidth={1.5} aria-hidden />
                <span className="q-tg-pick-nm">{t("dialogs:groups.dialog.create", { name })}</span>
              </button>
            ) : null}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={closeGroupDialog}>
              {t("common:cancel")}
            </Button>
            <Button type="submit" disabled={busy || !name}>
              <SwapLabel
                labels={[
                  t("dialogs:groups.dialog.createShort"),
                  t("dialogs:groups.dialog.move"),
                  t("dialogs:groups.dialog.add"),
                ]}
                on={exact ? (moving ? 1 : 2) : 0}
              />
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

/** **Rename group…**: the new name reaches every computer with a member. */
function RenameForm({ dialog, group }: { dialog: GroupDialog; group: MergedGroup }) {
  const { t } = useTranslation(["sidebar", "dialogs", "common"]);
  const [value, setValue] = useState(group.name);
  const [busy, setBusy] = useState(false);
  const name = cleanGroupName(value);

  const submit = async () => {
    if (busy || !name) return;
    if (name === group.name) {
      closeGroupDialog();
      return;
    }
    setBusy(true);
    const ok = await renameThreadGroup(group, name);
    setBusy(false);
    if (ok) closeSavedDialog(dialog);
  };

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) closeGroupDialog();
      }}
    >
      <DialogContent size="sm">
        <form
          className="contents"
          onSubmit={(event) => {
            event.preventDefault();
            void submit();
          }}
        >
          <DialogHeader>
            <DialogTitle>{t("groups.renameDialog.title")}</DialogTitle>
            <DialogDescription>{t("dialogs:groups.renameDialog.description")}</DialogDescription>
          </DialogHeader>
          <DialogBody className="gap-2">
            <Input
              aria-label={t("dialogs:groups.renameDialog.name")}
              value={value}
              autoFocus
              maxLength={160}
              disabled={busy}
              onChange={(event) => setValue(event.currentTarget.value)}
            />
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={closeGroupDialog}>
              {t("common:cancel")}
            </Button>
            <Button type="submit" disabled={busy || !name}>
              {t("dialogs:groups.renameDialog.save")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
