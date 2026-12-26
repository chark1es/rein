import type { HostId, RuntimeMode } from "@/gen";

import {
  DEFAULT_NEW_THREAD_WORKSPACE,
  type DraftChoices,
  type DraftRevision,
  type DraftStore,
  normalizeWorkspace,
  sameRevision,
} from "./drafts";
import type { PullRequestStart } from "./pullStart";

/**
 * The New thread dialog's prompt box remembers text per host and folder.
 *
 * The dialog can be opened before the daemon has named a host, and the user
 * can change the host or the folder at any time. This session keeps the box in
 * step with one slot: the host and folder whose draft it currently shows. The
 * box cannot be typed in until a host is bound, so there is no provisional
 * text to move around; a host change simply shows that host's slot. Typing may
 * move the slot to the folder on screen, but only while that folder has no
 * saved draft of its own: a keystroke never replaces another folder's draft.
 */

export type NewThreadDraftSnapshot = DraftChoices & {
  host: HostId | "";
  workspace: string;
  text: string;
};

/**
 * What a Start press sends: the text on screen, the folder the thread will run
 * in, and the slot (with its revision) that text was loaded from or written to.
 */
export type NewThreadDraftSubmission = {
  host: HostId;
  /** Folder for the request; the visible text is sent here even if it came from another slot. */
  workspace: string;
  text: string;
  /** The slot the visible text belongs to. */
  slotWorkspace: string;
  revision: DraftRevision | null;
  /**
   * The text sent was a recalled prompt, not the slot's draft: a successful
   * start leaves the draft where it is (ADR-119).
   */
  keepDraft?: boolean;
};

export type NewThreadDraftOptions = {
  /** Folder a preset asked for; the user (or the dialog) chose it explicitly. */
  workspace?: string | undefined;
};

export class NewThreadDraftSession {
  private readonly store: DraftStore;
  private host: HostId | "" = "";
  /** The slot whose draft is on screen. */
  private workspace: string;
  private text = "";
  private pickedMode: RuntimeMode | undefined;
  private pull: PullRequestStart | undefined;
  /** The revision of the text on screen: loaded, or returned by the last write. */
  private revision: DraftRevision | null = null;
  private workspaceChosen: boolean;
  private bound = false;
  /** How often another draft came on screen; typing leaves it as it is. */
  loads = 0;

  constructor(store: DraftStore, options: NewThreadDraftOptions = {}) {
    this.store = store;
    const workspace = options.workspace ?? DEFAULT_NEW_THREAD_WORKSPACE;
    this.workspace = normalizeWorkspace(workspace) || DEFAULT_NEW_THREAD_WORKSPACE;
    this.workspaceChosen =
      options.workspace !== undefined && normalizeWorkspace(options.workspace).length > 0;
  }

  snapshot(): NewThreadDraftSnapshot {
    return {
      host: this.host,
      workspace: this.workspace,
      text: this.text,
      ...this.choices(),
    };
  }

  private choices(): DraftChoices {
    return {
      ...(this.pickedMode ? { pickedMode: this.pickedMode } : {}),
      ...(this.pull ? { pull: this.pull } : {}),
    };
  }

  /**
   * The first host the dialog resolves on open. Later host-list refreshes do
   * not reset the form, and a preset/folder the user chose wins over the
   * remembered one.
   */
  adoptHost(host: HostId): NewThreadDraftSnapshot {
    if (this.bound) return this.snapshot();
    this.bound = true;
    return this.bind(host, !this.workspaceChosen);
  }

  /**
   * The dialog's default host changed before the user picked one (the daemon
   * naming its own host, or a reconnect to another daemon). Show the new
   * host's slot; the old host's text stays where it was saved.
   */
  rebindHost(host: HostId): NewThreadDraftSnapshot {
    if (host === this.host) return this.snapshot();
    this.bound = true;
    return this.bind(host, !this.workspaceChosen);
  }

  /** The user picked a host in the dropdown. */
  selectHost(host: HostId): NewThreadDraftSnapshot {
    if (host === this.host) return this.snapshot();
    this.bound = true;
    return this.bind(host, false);
  }

  /**
   * The user committed the folder field (blur, Enter or a preset). The prompt
   * box switches to that folder's draft only now, not on every keystroke. An
   * empty field is the default folder, which is the slot it will actually use.
   */
  commitWorkspace(workspace: string): NewThreadDraftSnapshot {
    const next = normalizeWorkspace(workspace) || DEFAULT_NEW_THREAD_WORKSPACE;
    this.workspaceChosen = true;
    if (next === this.workspace) {
      if (this.host) this.store.writeLastWorkspace(this.host, next);
      return this.snapshot();
    }
    this.workspace = next;
    if (this.host) this.store.writeLastWorkspace(this.host, next);
    this.loadSlot();
    return this.snapshot();
  }

  /**
   * Show another folder's slot without committing it: the automatic first
   * project, or a path typed in the field on its first keystroke. The slot
   * moves so the text belongs to the folder on screen, but the folder is not
   * remembered as the last one used.
   */
  showWorkspace(workspace: string): NewThreadDraftSnapshot {
    const next = normalizeWorkspace(workspace) || DEFAULT_NEW_THREAD_WORKSPACE;
    if (next !== this.workspace) {
      this.workspace = next;
      this.loadSlot();
    }
    return this.snapshot();
  }

  /**
   * The user typed in the prompt box. False, with nothing changed, when the
   * slot has another draft than the one on screen (see {@link sync}), as for
   * the two below.
   */
  setText(text: string): boolean {
    return this.edit(text, this.choices());
  }

  pickMode(pickedMode: RuntimeMode): boolean {
    return this.edit(this.text, { ...this.choices(), pickedMode });
  }

  /** The pull request the thread starts on, or none any more: saved without text, too. */
  setPull(pull: PullRequestStart | undefined): boolean {
    const { pull: _before, ...rest } = this.choices();
    return this.edit(this.text, { ...rest, ...(pull ? { pull } : {}) });
  }

  private edit(text: string, choices: DraftChoices): boolean {
    if (this.host) {
      const there = this.store.readNewThreadDraftRevision(this.host, this.workspace);
      if (there !== null && !sameRevision(there, this.revision)) return false;
      this.revision = this.store.writeNewThreadDraft(this.host, this.workspace, text, choices);
    }
    this.text = text;
    this.pickedMode = choices.pickedMode;
    this.pull = choices.pull;
    return true;
  }

  /**
   * What Start sends for the folder on screen. The folder is only used for the
   * request: the visible text stays where it is, and the slot it came from is
   * what a successful start clears.
   */
  submission(folder: string): NewThreadDraftSubmission | null {
    if (!this.host) return null;
    return {
      host: this.host,
      workspace: normalizeWorkspace(folder) || DEFAULT_NEW_THREAD_WORKSPACE,
      text: this.text,
      slotWorkspace: this.workspace,
      revision: this.revision,
    };
  }

  /**
   * Takes over what the bound slot has when that is no longer what is on
   * screen: a refused start, a share, a stash or another tab changed it. True
   * when it did.
   */
  sync(): boolean {
    if (!this.host) return false;
    const there = this.store.readNewThreadDraftRevision(this.host, this.workspace);
    if (sameRevision(there, this.revision)) return false;
    this.loadSlot();
    return true;
  }

  private bind(host: HostId, rememberWorkspace: boolean): NewThreadDraftSnapshot {
    this.host = host;
    if (rememberWorkspace) {
      const last = this.store.readLastWorkspace(host);
      if (last.length > 0) this.workspace = normalizeWorkspace(last);
    }
    this.loadSlot();
    // Only a folder the user committed or started in is remembered. Merely
    // showing the default (or an automatic first-project choice) must not
    // become the folder the next open starts in.
    return this.snapshot();
  }

  private loadSlot(): void {
    if (!this.host) return;
    this.loads += 1;
    const entry = this.store.readNewThreadDraftEntry(this.host, this.workspace);
    this.text = entry.text;
    this.pickedMode = entry.pickedMode;
    this.pull = entry.pull;
    this.revision = entry.revision;
  }
}
