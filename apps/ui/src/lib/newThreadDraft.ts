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

/**
 * The host a slot is kept under: `host` names it for its daemon, and `slotHost`,
 * where it says more, for this device (`newThreadHost`, ADR-323).
 */
export function slotHostOf({ host, slotHost }: { host: string; slotHost?: string | undefined }) {
  return slotHost ?? host;
}

export type NewThreadDraftSnapshot = DraftChoices & {
  host: HostId | "";
  slotHost?: string;
  workspace: string;
  text: string;
};

/**
 * What a Start press sends: the text on screen, the folder the thread will run
 * in, and the slot (with its revision) that text was loaded from or written to.
 */
export type NewThreadDraftSubmission = {
  host: HostId;
  /** See {@link slotHostOf}: the computer it was pressed on, whichever is in front later. */
  slotHost?: string;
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
  /** Which computer a host is on now, asked for whenever one is bound. */
  slotHost?: ((host: HostId) => string) | undefined;
  /** Puts an older build's draft into a slot that opens and is empty; whether it did. */
  takeOld?: ((slotHost: string, workspace: string) => boolean) | undefined;
};

export class NewThreadDraftSession {
  private readonly store: DraftStore;
  private host: HostId | "" = "";
  private slotHost = "";
  private readonly slotHostFor: (host: HostId) => string;
  private readonly takeOld: (slotHost: string, workspace: string) => boolean;
  /** The slot whose draft is on screen. */
  private workspace: string;
  private text = "";
  private pickedMode: RuntimeMode | undefined;
  private pull: PullRequestStart | undefined;
  /** The revision of the text on screen: loaded, or returned by the last write. */
  private revision: DraftRevision | null = null;
  private workspaceChosen: boolean;
  private bound = false;

  constructor(store: DraftStore, options: NewThreadDraftOptions = {}) {
    this.store = store;
    this.slotHostFor = options.slotHost ?? ((host) => host);
    this.takeOld = options.takeOld ?? (() => false);
    const workspace = options.workspace ?? DEFAULT_NEW_THREAD_WORKSPACE;
    this.workspace = normalizeWorkspace(workspace) || DEFAULT_NEW_THREAD_WORKSPACE;
    this.workspaceChosen =
      options.workspace !== undefined && normalizeWorkspace(options.workspace).length > 0;
  }

  snapshot(): NewThreadDraftSnapshot {
    return {
      host: this.host,
      ...this.slot(),
      workspace: this.workspace,
      text: this.text,
      ...this.choices(),
    };
  }

  private slot(): { slotHost?: string } {
    return this.slotHost === this.host ? {} : { slotHost: this.slotHost };
  }

  /** Whether `host` is the one on screen, on the computer it was bound on. */
  private isBound(host: HostId): boolean {
    return host === this.host && this.slotHostFor(host) === this.slotHost;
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
    if (this.isBound(host)) return this.snapshot();
    this.bound = true;
    return this.bind(host, !this.workspaceChosen);
  }

  /** The user picked a host in the dropdown. */
  selectHost(host: HostId): NewThreadDraftSnapshot {
    if (this.isBound(host)) return this.snapshot();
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
      if (this.host) this.store.writeLastWorkspace(this.slotHost, next);
      // Opened again: which computer it is may be certain by now.
      this.openSlot();
      return this.snapshot();
    }
    this.workspace = next;
    if (this.host) this.store.writeLastWorkspace(this.slotHost, next);
    this.openSlot(true);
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
    const isOther = next !== this.workspace;
    this.workspace = next;
    this.openSlot(isOther);
    return this.snapshot();
  }

  /** The user typed in the prompt box. */
  setText(text: string): void {
    this.text = text;
    if (!this.host) return;
    this.revision = this.store.writeNewThreadDraft(
      this.slotHost,
      this.workspace,
      text,
      this.choices(),
    );
  }

  /** Keep a pick with the draft, never overwriting a newer edit in another tab. */
  pickMode(mode: RuntimeMode): void {
    this.pickedMode = mode;
    if (this.host) this.saveChoices();
  }

  /** The pull request the thread starts on, or none any more: saved without text, too. */
  setPull(pull: PullRequestStart | undefined): void {
    this.pull = pull;
    if (this.host) this.saveChoices();
  }

  private saveChoices(): void {
    const current = this.store.readNewThreadDraftRevision(this.slotHost, this.workspace);
    if (sameRevision(current, this.revision)) this.setText(this.text);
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
      ...this.slot(),
      workspace: normalizeWorkspace(folder) || DEFAULT_NEW_THREAD_WORKSPACE,
      text: this.text,
      slotWorkspace: this.workspace,
      revision: this.revision,
    };
  }

  /**
   * Read the bound slot again. The New thread dialog can edit the same slot
   * while it sits on top of the inbox, and another tab can change it too; the
   * box shows what the slot holds now.
   */
  reloadSlot(): NewThreadDraftSnapshot {
    this.loadSlot();
    return this.snapshot();
  }

  private bind(host: HostId, rememberWorkspace: boolean): NewThreadDraftSnapshot {
    this.host = host;
    this.slotHost = this.slotHostFor(host);
    if (rememberWorkspace) {
      const last = this.store.readLastWorkspace(this.slotHost);
      if (last.length > 0) this.workspace = normalizeWorkspace(last);
    }
    this.openSlot(true);
    // Only a folder the user committed or started in is remembered. Merely
    // showing the default (or an automatic first-project choice) must not
    // become the folder the next open starts in.
    return this.snapshot();
  }

  /** The box opens on the slot, on `another` one or the same again. */
  private openSlot(another = false): void {
    const isTaken = this.host !== "" && this.takeOld(this.slotHost, this.workspace);
    if (another || isTaken) this.loadSlot();
  }

  private loadSlot(): void {
    if (!this.host) return;
    const entry = this.store.readNewThreadDraftEntry(this.slotHost, this.workspace);
    this.text = entry.text;
    this.pickedMode = entry.pickedMode;
    this.pull = entry.pull;
    this.revision = entry.revision;
  }
}
