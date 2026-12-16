import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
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
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import type { MoveFailure, MoveTarget, ProtoError } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { joinSentences } from "@/lib/i18n/sentences";
import { threadTarget, useApp } from "@/lib/store/appStore";
import { reachableMachines, showComputerMove, useMoveHarness } from "./computerMove";

type Options = { targets: MoveTarget[]; reason: MoveFailure | null };

export function ComputerMoveDialog({ id }: { id: string }) {
  const { t } = useTranslation(["sidebar", "common"]);
  const [options, setOptions] = useState<Options | null>(null);
  const [computer, setComputer] = useState("");
  const [project, setProject] = useState("");
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<ProtoError | null>(null);
  const failed = failure && errorWords(failure);
  const harness = useMoveHarness(id);
  const online = useApp((state) =>
    JSON.stringify(reachableMachines(state).map((entry) => entry.id)),
  );
  const connected = new Set<string>(JSON.parse(online));
  const sourceOnline = useApp((state) => {
    const { key, client } = threadTarget(id, state);
    return !!client && reachableMachines(state).some((entry) => entry.key === key);
  });
  const sourceName = useApp(
    (state) => state.machines[threadTarget(id, state).key ?? ""]?.name ?? "",
  );
  useEffect(() => {
    let current = true;
    async function load() {
      try {
        const { client, threadId } = threadTarget(id);
        const reply = await client?.request({ type: "thread_move_options", thread_id: threadId });
        if (current && reply) setOptions(reply);
        else if (current) setOptions({ targets: [], reason: "offline" });
      } catch (error) {
        if (current) setFailure(toProtoError(error));
      }
    }
    void load();
    return () => {
      current = false;
    };
  }, [id]);
  const eligible =
    options?.targets.filter(
      (target) => !target.reason && target.projects.length > 0 && connected.has(target.computer),
    ) ?? [];
  const chosen =
    eligible.find((target) => target.computer === computer) ??
    (!computer && eligible.length === 1 ? eligible[0] : undefined);
  const path =
    chosen?.projects.length === 1
      ? chosen.projects[0]
      : chosen?.projects.find((p) => p.id === project);
  const close = () => showComputerMove(null);
  const submit = async () => {
    if (!chosen || !path || busy || !sourceOnline) return;
    const { client, threadId } = threadTarget(id);
    if (!client) return;
    setFailure(null);
    setBusy(true);
    try {
      await client.request({
        type: "move_thread_to_computer",
        thread_id: threadId,
        computer: chosen.computer,
        project_id: path.id,
      });
      // The ordinary upsert is authoritative. The reply can arrive after
      // another state change and must never reopen a fenced composer.
      close();
    } catch (error) {
      setFailure(toProtoError(error));
      setBusy(false);
    }
  };
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) close();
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
            <DialogTitle>{t("computerMove.title")}</DialogTitle>
            <DialogDescription>{t("computerMove.description")}</DialogDescription>
          </DialogHeader>
          <DialogBody className="gap-3">
            {!options && !failed ? (
              <LoadingState label={t("computerMove.choose")}>
                <Skeleton shape="block" height={36} width="100%" />
              </LoadingState>
            ) : null}
            {eligible.length ? (
              <ChipSelect
                block
                label={t("computerMove.computer")}
                placeholder={t("computerMove.choose")}
                value={chosen?.computer ?? ""}
                options={eligible.map((target) => ({ value: target.computer, label: target.name }))}
                onChange={(value) => {
                  setComputer(value);
                  setProject("");
                }}
              />
            ) : null}
            {chosen && chosen.projects.length > 1 ? (
              <ChipSelect
                block
                label={t("computerMove.project")}
                placeholder={t("computerMove.pick")}
                value={path?.id ?? ""}
                options={chosen.projects.map((p) => ({ value: p.id, label: p.path }))}
                onChange={setProject}
              />
            ) : null}
            {chosen?.projects.length === 1 ? (
              <p className="q-field-note q-mono m-0 [overflow-wrap:anywhere]">{path?.path}</p>
            ) : null}
            {failed ? (
              <p className="q-field-note m-0 [overflow-wrap:anywhere]" role="alert">
                {joinSentences([failed.message, failed.hint])}
              </p>
            ) : null}
            {options && (!sourceOnline || !eligible.length) && !failed ? (
              <p className="q-field-note m-0">
                {options.reason
                  ? t(`computerMove.${options.reason}`, { computer: sourceName, harness })
                  : options.targets.some((target) => !target.reason)
                    ? t("computerMove.needBoth")
                    : options.targets.length === 0
                      ? t("computerMove.noTargets")
                      : null}
              </p>
            ) : null}
            {options?.targets.map((target) =>
              target.reason ? (
                <p className="q-field-note m-0" key={target.computer}>
                  {t(`computerMove.${target.reason}`, { computer: target.name, harness })}
                </p>
              ) : null,
            )}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="secondary" onClick={close}>
              {t("common:cancel")}
            </Button>
            <Button type="submit" disabled={!path || !sourceOnline || busy}>
              {t("computerMove.submit")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
