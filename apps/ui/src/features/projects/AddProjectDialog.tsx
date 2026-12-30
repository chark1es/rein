import "@/styles/viewParts.css";
import "@/styles/projectDialogs.css";

import { Radio, RadioGroup } from "@ui-sdk/react/radio";
import {
  ArrowDownToLineIcon,
  ArrowUpIcon,
  CheckIcon,
  FolderGit2Icon,
  FolderIcon,
  FolderOpenIcon,
  FolderPlusIcon,
  GitBranchIcon,
  HomeIcon,
} from "lucide-react";
import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
import { CompactPicker } from "@/components/thread/CompactPicker";
import { extractDroppedPaths } from "@/components/thread/useFileDrop";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "@/components/ui/collapsible";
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
import { Tip } from "@/components/ui/tooltip";
import { clearPendingAdd, markAdded } from "@/features/newThread/continueAfterAdd";
import { duplicateDrop, registerNativeDropTarget } from "@/features/wsl/nativeDrop";
import { isWindowsPath, wslDistroFromPlatform } from "@/features/wsl/wslPaths";
import { translatePathForWsl } from "@/features/wsl/wslStore";
import type { DirectoryListing, ProjectSource } from "@/gen";
import { machineName } from "@/hooks/use-inbox-input";
import { isImeKey } from "@/lib/softwareKeyboard";
import {
  closeAddProject,
  connectedMachines,
  getState,
  moveFrontNow,
  pushToast,
  sliceFor,
  useApp,
} from "@/lib/store/appStore";
import { LOCAL_MACHINE, type MachineKey } from "@/lib/store/machines";
import { cn } from "@/lib/utils";
import { CloneProgress } from "./CloneProgress";
import {
  cancelClone,
  cloneDialogShown,
  detachClone,
  forgetClone,
  loadProjectSettings,
  startClone,
  useClones,
} from "./cloneStore";
import { ImportPanel } from "./ImportPanel";
import { detachImport, startImport, useImportState } from "./importStore";
import { addProject, browseDirectories, shortPath, useProjects } from "./store";

type Mode = "open" | "new" | "clone" | "import";

/** Each way to add a project; its label and hint are `addProject.modes.<value>`. */
const MODES: Array<{ value: Mode; icon: typeof FolderIcon }> = [
  { value: "open", icon: FolderOpenIcon },
  { value: "new", icon: FolderPlusIcon },
  { value: "clone", icon: GitBranchIcon },
  { value: "import", icon: ArrowDownToLineIcon },
];

/** The folder `git clone` would create for a URL or `owner/repo`. */
export function cloneFolderName(url: string): string {
  const tail = url
    .trim()
    .replace(/\/+$/, "")
    .split(/[/:]/)
    .pop()
    ?.replace(/\.git$/, "");
  return tail && tail !== "." && tail !== ".." ? tail : "";
}

/** Joins with the host's separator: `\\` for a Windows path, `/` otherwise. */
export function joinPath(parent: string, name: string): string {
  const windows = /^[A-Za-z]:\\|^\\\\/.test(parent);
  const sep = windows ? "\\" : "/";
  return `${parent.replace(windows ? /\\+$/ : /\/+$/, "")}${sep}${name}`;
}

/** Lists folders on the host; clicking one opens it. */
function FolderBrowser({
  listing,
  loading,
  error,
  wslDistro,
  onOpen,
}: {
  listing: DirectoryListing | null;
  loading: boolean;
  error: string | null;
  wslDistro?: string | null;
  /** A path still being translated counts as a folder being read. */
  onOpen: (path: string | null | Promise<string>) => void;
}) {
  const { t } = useTranslation("dialogs");
  const [draft, setDraft] = useState("");
  const dropId = useId();
  const home = listing?.home ?? null;
  /** Words typed since the last folder was asked for: an answer never replaces them. */
  const typed = useRef(false);
  useEffect(() => {
    if (listing && !typed.current) setDraft(shortPath(listing.path, home));
  }, [listing, home]);

  const openPath = useCallback(
    (raw: string | null) => {
      typed.current = false;
      if (raw && wslDistro && isWindowsPath(raw)) {
        onOpen(
          translatePathForWsl(wslDistro, raw).then((translated) => {
            if (!typed.current) setDraft(translated);
            return translated;
          }),
        );
        return;
      }
      onOpen(raw);
    },
    [onOpen, wslDistro],
  );

  useEffect(
    () =>
      registerNativeDropTarget(dropId, (entries) => {
        const first = entries[0]?.path;
        if (first && !duplicateDrop(dropId, [first], true)) openPath(first);
      }),
    [dropId, openPath],
  );

  return (
    <section
      className="q-fb"
      data-wsl-drop={dropId}
      aria-label={t("addProject.folders")}
      onDragOver={(event) => {
        const types = Array.from(event.dataTransfer?.types ?? []);
        if (types.includes("Files") || types.includes("text/uri-list")) {
          event.preventDefault();
          event.dataTransfer.dropEffect = "copy";
        }
      }}
      onDrop={(event) => {
        const types = Array.from(event.dataTransfer?.types ?? []);
        const dropped = extractDroppedPaths(event.dataTransfer, wslDistro ?? null);
        if (dropped.length === 0) {
          // Keep the webview from navigating away on Files-only folder drops
          // while `onNativeDrop` delivers the native OS path from the shell.
          if (types.includes("Files")) event.preventDefault();
          return;
        }
        event.preventDefault();
        const first = dropped[0];
        if (first) {
          if (!duplicateDrop(dropId, [first])) openPath(first);
        }
      }}
    >
      <div className="q-fb-bar">
        <Tip label={t("addProject.upFolder")}>
          <button
            type="button"
            className="q-ibtn"
            aria-label={t("addProject.upFolder")}
            disabled={!listing?.parent}
            onClick={() => openPath(listing?.parent ?? null)}
          >
            <ArrowUpIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
        <Tip label={t("addProject.homeFolder")}>
          <button
            type="button"
            className="q-ibtn"
            aria-label={t("addProject.homeFolder")}
            onClick={() => openPath("~")}
          >
            <HomeIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
        <input
          className="q-input q-mono"
          aria-label={t("addProject.folderPath")}
          value={draft}
          spellCheck={false}
          autoCapitalize="none"
          autoCorrect="off"
          onChange={(event) => {
            typed.current = true;
            setDraft(event.target.value);
          }}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !isImeKey(event)) {
              event.preventDefault();
              // As typed: a folder's name may end with a space (ADR-314).
              openPath(draft.trim() ? draft : "~");
            }
          }}
          onBlur={() => {
            const current = listing ? shortPath(listing.path, home) : "";
            if (draft.trim() && draft !== current) openPath(draft);
            else typed.current = false;
          }}
        />
      </div>
      <ul
        className="q-fb-list"
        aria-label={t("addProject.folders")}
        aria-busy={(loading && Boolean(listing)) || undefined}
      >
        {error ? (
          <li className="q-fb-msg err">{error}</li>
        ) : loading && !listing ? (
          <li>
            <LoadingState label={t("addProject.readingFolders")}>
              {["38%", "52%", "30%", "46%", "34%"].map((width) => (
                <div key={width} className="q-fb-row">
                  <Skeleton shape="block" width={14} height={14} style={{ borderRadius: 3 }} />
                  <Skeleton width={width} height={10} />
                </div>
              ))}
            </LoadingState>
          </li>
        ) : listing && listing.entries.length === 0 ? (
          <li className="q-fb-msg">{t("addProject.noFolders")}</li>
        ) : (
          listing?.entries.map((entry) => (
            <li key={entry.path}>
              <button type="button" className="q-fb-row" onClick={() => openPath(entry.path)}>
                {entry.git ? (
                  <FolderGit2Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                ) : (
                  <FolderIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                )}
                <span className="q-fb-nm">{entry.name}</span>
                {entry.git ? <span className="q-faint tag">git</span> : null}
              </button>
            </li>
          ))
        )}
      </ul>
    </section>
  );
}

/**
 * The folders of one computer's host (ADR-134). Each listing is bound to the
 * computer it was read on and to its request: an answer to a request that a
 * later one (another folder, another computer) superseded is dropped, so a
 * slow reply never shows one computer's folders under another's name.
 */
export function useFolderBrowser(open: boolean, machine: MachineKey | null) {
  const [shown, setShown] = useState<{
    listing: DirectoryListing;
    machine: MachineKey | null;
  } | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const latest = useRef(0);

  const go = useCallback(
    /** True when listed, false when refused, null when a later request superseded it. */
    async (path: string | null | Promise<string>): Promise<boolean | null> => {
      const request = ++latest.current;
      setLoading(true);
      const from = path instanceof Promise ? await path : path;
      if (request !== latest.current) return null;
      const result = await browseDirectories(from, machine ?? undefined);
      if (request !== latest.current) return null;
      setLoading(false);
      if ("error" in result) {
        setError(result.error);
        return false;
      }
      setError(null);
      setShown({ listing: result.listing, machine });
      return true;
    },
    [machine],
  );

  useEffect(() => {
    if (!open) {
      // A reply still on its way for a closed dialog shows nowhere.
      latest.current += 1;
      return;
    }
    setShown(null);
    setError(null);
    // Most people keep projects in ~/code; fall back to home.
    void go("~/code").then((ok) => {
      if (ok === false) void go(null);
    });
  }, [open, go]);

  // A listing read on another computer is never this one's.
  const listing = shown && shown.machine === machine ? shown.listing : null;
  /** The folder on screen is the one asked for last, and could be read. */
  const settled = listing !== null && !loading && error === null;
  return { listing, loading, error, settled, go };
}

/**
 * Adds a project the way T3 Code does: open an existing folder, create a new
 * one (optionally with `git init`), or clone a repository, all on the host.
 */
export function AddProjectDialog() {
  const { t } = useTranslation(["dialogs", "common"]);
  const open = useApp((state) => state.ui.addProjectOpen);
  const localHostId = useApp((state) => state.localHostId);
  const wslDistro = useApp((state) =>
    state.localHostId ? wslDistroFromPlatform(state.hosts[state.localHostId]?.platform) : null,
  );
  const focus = useApp((state) => state.focus);
  const many = useApp((state) => Object.keys(state.elsewhere).length > 0);
  const machineLabel = useApp((state) =>
    state.focus ? machineName(state.focus, state.machines[state.focus]?.name) : null,
  );
  // With more than one computer, the dialog names the computer it adds to
  // (ADR-134); with one, its host as before.
  const hostName = useApp((state) =>
    many && machineLabel
      ? machineLabel
      : state.localHostId
        ? (state.hosts[state.localHostId]?.name ?? state.localHostId)
        : null,
  );
  const connection = useApp((state) => state.connection.status);
  const [mode, setMode] = useState<Mode>("open");
  const [name, setName] = useState("");
  const [gitInit, setGitInit] = useState(true);
  const [url, setUrl] = useState("");
  // An untouched name follows the URL and leaves collision handling to the host.
  const [folderName, setFolderName] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  // The import pane's selection and run are the dialog's computer's only.
  const importMachine = focus ?? LOCAL_MACHINE;
  const importSelected = useImportState((state) =>
    state.machine === importMachine ? state.selected.length : 0,
  );
  const importStarting = useImportState(
    (state) => state.machine === importMachine && state.starting,
  );
  const importRunning = useImportState(
    (state) => state.machine === importMachine && (state.progress?.running ?? false),
  );
  const [advanced, setAdvanced] = useState(false);
  const browser = useFolderBrowser(open, focus);
  const managedRoot = useClones((state) => state.settings?.managed_root ?? null);
  const watched = useClones((state) =>
    state.watching ? (state.clones[state.watching] ?? null) : null,
  );
  const knownHome = useProjects((state) => state.home);
  // One number per opening (ADR-134). A request's busy, error and close
  // belong to the opening that sent it; a reply for a closed or earlier
  // opening never touches a later one.
  const opening = useRef(0);

  useEffect(() => {
    opening.current += 1;
    if (!open) return;
    // Every opening starts empty (ADR-134): a clone or import an earlier
    // one started goes on without it and ends in a toast.
    setMode("open");
    setName("");
    setGitInit(true);
    setUrl("");
    setFolderName(null);
    setAdvanced(false);
    setBusy(false);
    setProblem(null);
    void loadProjectSettings(getState().focus);
  }, [open]);

  useEffect(() => {
    cloneDialogShown(open);
    if (!open) detachImport();
  }, [open]);

  // Another computer, chosen here or brought to the front under the dialog,
  // detaches the work in flight whatever was showing (ADR-134 rule 4): it
  // goes on, ends in a notice, and the dialog shows the new computer's form.
  const shownOn = useRef(focus);
  useEffect(() => {
    if (shownOn.current === focus) return;
    shownOn.current = focus;
    if (!open) return;
    opening.current += 1;
    setBusy(false);
    setProblem(null);
    detachImport();
    detachClone();
  }, [open, focus]);

  // Another computer chosen while the dialog is open has its own clone folder.
  const settingsHost = useRef(localHostId);
  useEffect(() => {
    if (!open || settingsHost.current === localHostId) return;
    settingsHost.current = localHostId;
    void loadProjectSettings(getState().focus);
  }, [open, localHostId]);

  // A finished clone closes the dialog (a toast says where it went); a
  // cancelled one goes back to the form with the URL still in it.
  useEffect(() => {
    if (!watched) return;
    if (watched.state === "done") {
      forgetClone(watched.clone_id);
      if (open) closeAddProject();
    } else if (watched.state === "cancelled") {
      forgetClone(watched.clone_id);
    }
  }, [watched, open]);

  const listing = browser.listing;
  const home = listing?.home ?? knownHome;
  const suggestedName = cloneFolderName(url);
  const customFolder = folderName?.trim() || null;
  const cloneName = customFolder ?? suggestedName;
  // Only a clone this opening of the dialog started is ever watched (ADR-134).
  const showingClone = watched !== null && watched.state !== "done";

  const summary = useMemo(() => {
    // Join before shortening to ~ so the host's drive or UNC prefix determines the separator.
    if (mode === "clone") {
      const parent = advanced ? listing?.path : managedRoot;
      if (!parent) return null;
      return cloneName
        ? t("addProject.summary.clone", { path: shortPath(joinPath(parent, cloneName), home) })
        : t("addProject.summary.cloneIn", { path: shortPath(parent, home) });
    }
    if (!listing) return null;
    if (mode === "open") {
      return t(listing.git ? "addProject.summary.openGit" : "addProject.summary.open", {
        path: shortPath(listing.path, home),
      });
    }
    if (mode === "new") {
      return name.trim()
        ? t(gitInit ? "addProject.summary.newGit" : "addProject.summary.new", {
            path: shortPath(joinPath(listing.path, name.trim()), home),
          })
        : t("addProject.summary.newIn", { path: shortPath(listing.path, home) });
    }
    return null;
  }, [listing, mode, advanced, managedRoot, home, name, gitInit, cloneName, t]);

  const offline = connection !== "online" || !localHostId;
  // The dialog's own work, from its submit until it ends or is detached
  // (ADR-134 rule 4). While it runs, or while a shown clone's result waits
  // for Close or Try again, the dialog shows that work only: no way to add
  // and no computer choice. While its computer is away nothing here waits on
  // it: the work is shown as interrupted, with the computer choice; its next
  // handshake reads the work again, and its end comes as a notice.
  const importing = importStarting || importRunning;
  const working = busy || importing || watched?.state === "running";
  const interrupted = offline && working;
  const occupied = working || showingClone;
  const view: Mode | "cloning" = showingClone ? "cloning" : importing ? "import" : mode;
  const ready =
    !offline &&
    (mode === "import"
      ? importSelected > 0 && !importStarting && !importRunning
      : mode === "clone"
        ? !busy &&
          url.trim().length > 0 &&
          (advanced ? browser.settled && cloneName.length > 0 : true)
        : !busy &&
          browser.settled &&
          (mode === "open" || (mode === "new" && name.trim().length > 0)));

  const submit = async () => {
    if (mode === "import") {
      if (!ready) return;
      await startImport();
      return;
    }
    if (mode === "clone") {
      if (!ready) return;
      const sent = opening.current;
      const repo = cloneName;
      setBusy(true);
      setProblem(null);
      // Cloned on the computer whose folders the dialog shows, captured now:
      // its reply and its end stay that computer's (ADR-134).
      const started = await startClone(
        {
          url,
          parent: advanced && listing ? listing.path : null,
          folder: customFolder,
        },
        focus,
      );
      if (sent !== opening.current) {
        // Its opening is gone: a refusal is a notice, never a later form's.
        if ("error" in started) {
          pushToast({
            title: t("addProject.clone.failed", { name: repo }),
            description: started.error,
            variant: "error",
          });
        }
        return;
      }
      setBusy(false);
      if ("error" in started) setProblem(started.error);
      return;
    }
    if (!ready || !listing) return;
    const source: ProjectSource =
      mode === "open"
        ? { type: "existing", path: listing.path }
        : mode === "new"
          ? { type: "new_folder", parent: listing.path, name: name.trim(), git_init: gitInit }
          : {
              type: "clone",
              url: url.trim(),
              parent: listing.path,
              name: customFolder,
            };
    const sent = opening.current;
    setBusy(true);
    setProblem(null);
    // Added on the computer whose folders were listed, never another one
    // brought to the front since.
    const result = await addProject(source, undefined, focus ?? undefined);
    // A reply for a closed or earlier opening says how it went in a notice
    // and leaves the dialog on screen alone.
    const same = sent === opening.current;
    if (same) setBusy(false);
    if ("error" in result) {
      if (same) setProblem(result.error);
      else
        pushToast({
          title: t("addProject.addFailed"),
          description: result.error,
          variant: "error",
        });
      return;
    }
    const project = result.project;
    if (same) {
      // A new thread waiting on this add continues in the project the daemon
      // returned, never in whatever the list shows last.
      markAdded(project, focus);
      closeAddProject();
    }
    pushToast({
      title: t("addProject.added", { name: project.name }),
      description: t("addProject.addedBody", { path: shortPath(project.path, home) }),
      variant: "success",
    });
  };

  const submitOnEnter = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "Enter" && !isImeKey(event)) {
      event.preventDefault();
      void submit();
    }
  };

  const openName = listing?.path.split(/[\\/]/).filter(Boolean).pop();
  // Everything the button can say in this view, so Cancel beside it stays put.
  const submitLabels =
    view === "import"
      ? [
          t("addProject.submit.import"),
          t("addProject.submit.importCount", { count: Math.max(importSelected, 1) }),
          t("addProject.submit.importing"),
        ]
      : mode === "clone"
        ? [t("addProject.submit.clone"), t("addProject.submit.cloning")]
        : mode === "new"
          ? [t("addProject.submit.create"), t("addProject.submit.creating")]
          : [
              openName
                ? t("addProject.submit.addNamed", { name: openName })
                : t("addProject.submit.addFolder"),
              t("addProject.submit.adding"),
            ];
  const submitShown = view === "import" ? (importing ? 2 : importSelected > 0) : busy;

  const retry = () => {
    if (watched) forgetClone(watched.clone_id);
    setProblem(null);
  };

  return (
    <Dialog open={open} onOpenChange={(value) => (value ? undefined : closeAddProject())}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("addProject.title")}</DialogTitle>
          <DialogDescription>
            {hostName
              ? t("addProject.description", { host: hostName })
              : t("addProject.descriptionNoHost")}
          </DialogDescription>
          {/* While its computer is away, another can be chosen: the work
              goes on and ends in a notice (ADR-134). */}
          {many && (!occupied || interrupted) ? <AddProjectMachine /> : null}
        </DialogHeader>
        <DialogBody>
          {occupied ? null : (
            <RadioGroup
              className="q-addp-modes"
              aria-label={t("addProject.howTo")}
              value={mode}
              onValueChange={(value) => {
                const next = MODES.find((option) => option.value === value);
                if (!next) return;
                setMode(next.value);
                setProblem(null);
              }}
            >
              {MODES.map((option) => (
                <Radio
                  key={option.value}
                  value={option.value}
                  className="q-addp-mode outline-none focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring"
                >
                  <option.icon className="q-icon" strokeWidth={1.5} aria-hidden />
                  <span className="q-addp-mode-t">
                    {t(`addProject.modes.${option.value}.label`)}
                  </span>
                  <span className="q-addp-mode-s">
                    {t(`addProject.modes.${option.value}.hint`)}
                  </span>
                  {mode === option.value ? (
                    <CheckIcon className="q-icon s14 tick" strokeWidth={2} aria-hidden />
                  ) : null}
                </Radio>
              ))}
            </RadioGroup>
          )}

          {view === "cloning" ? (
            watched ? (
              <CloneProgress clone={watched} home={home} />
            ) : null
          ) : view === "import" ? (
            <ImportPanel machine={importMachine} />
          ) : view === "clone" ? (
            <>
              <label className="q-addp-field">
                <span className="lab">{t("fields.repository")}</span>
                <input
                  className="q-input q-mono"
                  value={url}
                  placeholder={t("addProject.repoPlaceholder")}
                  spellCheck={false}
                  autoCapitalize="none"
                  autoCorrect="off"
                  autoComplete="off"
                  onChange={(event) => setUrl(event.target.value)}
                  onKeyDown={submitOnEnter}
                />
              </label>
              <label className="q-addp-field">
                <span className="lab">{t("addProject.folderName")}</span>
                <input
                  className="q-input q-mono"
                  value={folderName ?? suggestedName}
                  placeholder={suggestedName || "repo"}
                  spellCheck={false}
                  autoCapitalize="none"
                  autoCorrect="off"
                  autoComplete="off"
                  onChange={(event) => setFolderName(event.target.value)}
                  onBlur={() => {
                    if (!customFolder) setFolderName(null);
                  }}
                  onKeyDown={submitOnEnter}
                />
              </label>
              {summary ? <p className="q-addp-sum q-mono">{summary}</p> : null}
              <Collapsible open={advanced} onOpenChange={setAdvanced}>
                <CollapsibleTrigger className="text-xs">
                  {t("addProject.clone.advanced")}
                </CollapsibleTrigger>
                <CollapsiblePanel className="q-addp-adv">
                  <div className="q-addp-field">
                    <span className="lab">{t("addProject.folderLabel.clone")}</span>
                    <FolderBrowser
                      listing={listing}
                      loading={browser.loading}
                      error={browser.error}
                      wslDistro={wslDistro}
                      onOpen={(path) => void browser.go(path)}
                    />
                  </div>
                </CollapsiblePanel>
              </Collapsible>
              {problem ? (
                <div className="q-banner err" role="alert">
                  {problem}
                </div>
              ) : null}
            </>
          ) : (
            <>
              {view === "new" ? (
                <label className="q-addp-field">
                  <span className="lab">{t("fields.name")}</span>
                  <input
                    className="q-input"
                    value={name}
                    placeholder="my-project"
                    spellCheck={false}
                    autoCapitalize="none"
                    autoCorrect="off"
                    autoComplete="off"
                    onChange={(event) => setName(event.target.value)}
                    onKeyDown={submitOnEnter}
                  />
                </label>
              ) : null}

              <div className="q-addp-field">
                <span className="lab">{t(`addProject.folderLabel.${view}`)}</span>
                <FolderBrowser
                  listing={listing}
                  loading={browser.loading}
                  error={browser.error}
                  wslDistro={wslDistro}
                  onOpen={(path) => void browser.go(path)}
                />
              </div>

              {view === "new" ? (
                <label className="q-addp-check">
                  <input
                    type="checkbox"
                    className="sr-only"
                    checked={gitInit}
                    onChange={(event) => setGitInit(event.target.checked)}
                  />
                  <span className={cn("q-check", gitInit && "on")} aria-hidden>
                    {gitInit ? <CheckIcon className="q-icon s14" strokeWidth={2} /> : null}
                  </span>
                  {t("addProject.gitInit")}
                </label>
              ) : null}

              {summary ? (
                // Of the folder before, while the one asked for cannot be read.
                <p className={cn("q-addp-sum q-mono", browser.error && "invisible")}>{summary}</p>
              ) : null}
              {problem ? (
                <div className="q-banner err" role="alert">
                  {problem}
                </div>
              ) : null}
            </>
          )}
          {interrupted ? (
            <div className="q-banner" role="status">
              {t("addProject.interrupted", { host: hostName ?? "" })}
            </div>
          ) : null}
        </DialogBody>
        <DialogFooter>
          {showingClone && watched?.state === "running" ? (
            <>
              <Button
                variant="ghost"
                onClick={() => {
                  // The clone's toast offers "Start a thread" when it ends;
                  // no draft opens by itself minutes later.
                  clearPendingAdd();
                  closeAddProject();
                }}
              >
                {t("addProject.background")}
              </Button>
              <Button variant="destructive" onClick={() => void cancelClone(watched.clone_id)}>
                {t("addProject.clone.cancel")}
              </Button>
            </>
          ) : showingClone ? (
            <>
              <Button
                variant="ghost"
                onClick={() => {
                  retry();
                  closeAddProject();
                }}
              >
                {t("common:close")}
              </Button>
              <Button onClick={retry}>{t("addProject.clone.retry")}</Button>
            </>
          ) : (
            <>
              <Button variant="ghost" onClick={closeAddProject}>
                {/* Closing detaches a running import; its end is a notice. */}
                <SwapLabel
                  labels={[t("common:cancel"), t("addProject.background")]}
                  on={importing}
                />
              </Button>
              <Button onClick={() => void submit()} disabled={!ready}>
                <SwapLabel labels={submitLabels} on={submitShown} />
              </Button>
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/**
 * Which computer the project is added on, while more than one is connected
 * (ADR-134). Choosing another brings it to the front at once; the folders
 * below are then that computer's, and a thread open underneath opens again
 * once the dialog closes. It is not offered while work started here runs on
 * a connected computer (rule 4).
 */
function AddProjectMachine() {
  const { t } = useTranslation("dialogs");
  const focus = useApp((state) => state.focus);
  const names = useApp((state) => state.machines);
  // Read as one string so the selector's answer is stable between updates.
  const keys = useApp((state) =>
    connectedMachines(state)
      .map(
        (key) => `${key}\u0001${sliceFor(key, state)?.connection.status === "online" ? "1" : "0"}`,
      )
      .join("\u0000"),
  );
  if (focus === null || keys === "") return null;
  const options = keys
    .split("\u0000")
    .map((entry) => {
      const [key = "", up = "0"] = entry.split("\u0001");
      const label = machineName(key, names[key]?.name);
      return up === "1" || key === focus
        ? { value: key, label }
        : { value: key, label, disabled: true, hint: t("addProject.computerOffline") };
    })
    .sort((left, right) => left.label.localeCompare(right.label));
  return (
    <div className="mt-1 flex flex-wrap items-center gap-x-2">
      <CompactPicker
        kind="computer"
        label={t("newThread.chooser.computer")}
        placeholder={t("newThread.chooser.computer")}
        value={focus}
        groups={[{ key: "computers", label: t("newThread.chooser.computer"), options }]}
        side="bottom"
        align="start"
        triggerClassName="q-model -ms-1.5"
        onChange={(value) => {
          // The dialog needs that computer's folders now; a thread open
          // underneath opens again when the dialog closes.
          if (value !== "" && value !== focus) moveFrontNow(value, { park: true });
        }}
      />
    </div>
  );
}
