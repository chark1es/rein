import type { TFunction } from "i18next";
import { MonitorIcon } from "lucide-react";
import { type ReactNode, useMemo } from "react";
import { useTranslation } from "react-i18next";
import { CompactPicker } from "@/components/thread/CompactPicker";
import { useCapacities } from "@/features/autoMachine/capacityStore";
import { chooseByRoom } from "@/features/autoMachine/choose";
import { roomText } from "@/features/autoMachine/roomText";
import { preferenceOf, useAutoMachineSettings } from "@/features/autoMachine/settings";
import { placesOf, useProjectGroups } from "@/features/projects/store";
import type { CarriedDraft } from "@/features/threads/draftGroupDrop";
import { moveDraftTo } from "@/features/threads/groups";
import { machineName, useInboxInput } from "@/hooks/use-inbox-input";
import { projectKey } from "@/lib/grouping";
import { isOccupied } from "@/lib/promptStash";
import {
  chatPlaces,
  connectedMachines,
  type NewThreadPlace,
  type NewThreadTarget,
  rescopeThreadId,
  useApp,
} from "@/lib/store/appStore";

/** The menu row that picks the computer with the most room; no machine key looks like it. */
const BY_ROOM = "\u0000by-room";

/**
 * How the draft names its computer, after T3 Code: a muted monitor, and on a
 * phone "on ‹machine›" with a right chevron (its machine control under the
 * heading).
 */
export function machineTrigger(phone: boolean, t: TFunction<"dialogs">) {
  return {
    leading: (
      <MonitorIcon className="q-icon s14 shrink-0 text-fg-3" strokeWidth={1.5} aria-hidden />
    ),
    ...(phone
      ? {
          format: (machine: string) => t("newThread.onMachine", { machine }),
          chevron: "right" as const,
        }
      : {}),
  };
}

/**
 * Which computer the draft starts on, while more than one is connected
 * (ADR-134): the computers its project is on (every connected one for a
 * chat), in the composer controls' style. Choosing another moves the draft
 * there at once, into that computer's folder of the same project, with what
 * was typed; a computer the project is not on cannot be chosen. The project
 * remembers the computer once a thread starts there. With one computer it
 * shows `fallback` (the host chip) instead.
 *
 * While computers are chosen automatically, each row also says how much room
 * its computer has, and the first one moves the draft to the one with the
 * most. The draft never moves by itself: a computer chosen here stays.
 */
export function DraftMachineChip({
  preset,
  draft,
  fallback,
  phone = false,
}: {
  preset: NewThreadTarget | null;
  /** The draft on screen, carried whole to the other computer's empty draft. */
  draft: CarriedDraft;
  fallback: ReactNode;
  /** Named the way the phone's heading names it. */
  phone?: boolean;
}) {
  const { t } = useTranslation("dialogs");
  const focus = useApp((state) => state.focus);
  const names = useApp((state) => state.machines);
  const auto = useAutoMachineSettings();
  useCapacities();
  const keys = useApp((state) => connectedMachines(state).join("\u0000"));
  const chat = preset?.chat === true;
  // A chat can start on any connected computer; read as one string so the
  // selector's answer is stable between store updates.
  const chatKey = useApp((state) =>
    chat
      ? chatPlaces(state)
          .map((place) => `${place.machine}\u0001${place.host}`)
          .join("\u0000")
      : "",
  );
  const connected = keys === "" ? [] : keys.split("\u0000");
  const many = connected.length > 1 && focus !== null;
  // A draft opened without its places (the start screen's own) finds them
  // from the project's folders across computers.
  const { threads } = useInboxInput();
  const all = useMemo(() => Object.values(threads), [threads]);
  const needGroups = many && !chat && preset !== null && !preset.places;
  const groups = useProjectGroups(all, all, needGroups);
  const group = useMemo(() => {
    if (!needGroups || !preset?.workspace) return null;
    const key = projectKey({ host: preset.host, workspace_path: preset.workspace });
    return groups.find((candidate) => candidate.legacyKeys.includes(key)) ?? null;
  }, [needGroups, preset, groups]);
  const places = useMemo((): NewThreadPlace[] => {
    if (chat) {
      return chatKey === ""
        ? []
        : chatKey.split("\u0000").map((entry) => {
            const [machine = "", host = ""] = entry.split("\u0001");
            return { machine, host };
          });
    }
    if (preset?.places) return preset.places;
    return group ? placesOf(group) : [];
  }, [chat, chatKey, preset, group]);

  if (!many || focus === null) return <>{fallback}</>;
  const projectKeyForMemory = preset?.project ?? group?.key ?? null;
  const options = connected
    .map((key) => {
      const label = machineName(key, names[key]?.name);
      const available = key === focus || places.some((place) => place.machine === key);
      return available
        ? {
            value: key,
            label,
            ...(auto.automatic
              ? {
                  hint:
                    preferenceOf(auto, key) === "manual"
                      ? t("newThread.auto.manual")
                      : roomText(key, t),
                }
              : {}),
          }
        : { value: key, label, disabled: true, hint: t("newThread.notOnComputer") };
    })
    .sort((left, right) => left.label.localeCompare(right.label));

  return (
    <CompactPicker
      kind="computer"
      label={t("newThread.chooser.computer")}
      placeholder={t("newThread.chooser.computer")}
      value={focus}
      groups={[
        ...(auto.automatic && places.length > 1
          ? [
              {
                key: "auto",
                label: t("newThread.auto.label"),
                options: [{ value: BY_ROOM, label: t("newThread.auto.choose") }],
              },
            ]
          : []),
        { key: "computers", label: t("newThread.chooser.computer"), options },
      ]}
      side="top"
      align="start"
      triggerClassName="q-model"
      {...machineTrigger(phone, t)}
      onChange={(value) => {
        if (value === "" || value === focus) return;
        const here = places.find((candidate) => candidate.machine === focus) ?? null;
        const place =
          value === BY_ROOM
            ? chooseByRoom(places, here)
            : places.find((candidate) => candidate.machine === value);
        if (!place || place.machine === focus) return;
        // A thread is named from the computer in front, which changes.
        const references = (draft.references ?? []).map((chip) =>
          chip.kind === "thread"
            ? {
                ...chip,
                threadId: rescopeThreadId(chip.threadId, focus, place.machine) ?? chip.threadId,
              }
            : chip,
        );
        const carries = isOccupied({
          ...draft,
          references,
          attachments: Array(draft.filesLeft ?? 0),
        });
        // **New thread in group** (ADR-145): the group comes along.
        moveDraftTo(place, {
          places,
          ...(projectKeyForMemory ? { project: projectKeyForMemory } : {}),
          ...(carries ? { carry: { ...draft, references } } : {}),
        });
      }}
    />
  );
}
