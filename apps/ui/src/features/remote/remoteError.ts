import type { ConnectError } from "@/features/remote/connect";
import { i18n } from "@/lib/i18n";
import { isHostedWeb } from "@/lib/platform/hosted";

/**
 * Why the last remote action failed, as a kind rather than words.
 *
 * The store keeps the kind and the component words it with
 * {@link remoteErrorText}, so a language switch relabels an error that is
 * already on screen. `sent` is text the relay, the sign-in provider or the
 * shell wrote: it is shown as sent.
 */
export type RemoteError =
  | { kind: "sent"; text: string }
  | { kind: "noSignInWindow" }
  | { kind: "callbackState" }
  | { kind: "signInDenied" }
  | { kind: "signInExpired" }
  /** Revoked between sign-in start and completion; the key is already replaced. */
  | { kind: "revokedDuringSignIn" }
  /** Revoked from another device while signed in here. */
  | { kind: "deviceRemoved" }
  /** rein-connect refused this device's session for good (ADR-100). */
  | { kind: "sessionEnded" }
  /** The secure storage refused to save the session, after retries (ADR-100). */
  | { kind: "signInNotSaved" }
  /** The relay refused to remove a device for want of a scope (an older relay). */
  | { kind: "removeDeviceRefused" }
  | { kind: "noNoiseKey"; params: { name: string } }
  | { kind: "notPairingLink" }
  /** A pasted link or code that isn't one; it says nothing of a QR code. */
  | { kind: "notPairingLinkOrCode" }
  | { kind: "pairingExpired" }
  | { kind: "signInToScan" }
  | { kind: "signInToType" }
  | { kind: "otherConnect"; params: { url: string } }
  | { kind: "notApproved"; params: { name: string } }
  | { kind: "codesDiffer" }
  /** Account deletion started with no signed-in session on this device. */
  | { kind: "deleteSignedOut" }
  | { kind: "connectStatus"; params: { status: number } }
  /** Demo mode (ADR-069) never reaches a relay. */
  | { kind: "demoMode" };

/** The error in the active language; `sent` text is returned as is. */
export function remoteErrorText(error: RemoteError): string {
  switch (error.kind) {
    case "sent":
      return error.text;
    case "noSignInWindow":
      return i18n.t("shell:remoteErrors.connect.noSignInWindow");
    case "callbackState":
      return i18n.t("shell:remoteErrors.connect.callbackState");
    case "signInDenied":
      return i18n.t("shell:remoteErrors.connect.denied");
    case "signInExpired":
      return i18n.t("shell:remoteErrors.connect.expired");
    case "revokedDuringSignIn":
      return i18n.t("shell:remoteErrors.connect.revokedDuringSignIn");
    case "deviceRemoved":
      return i18n.t("shell:remoteErrors.connect.deviceRemoved");
    case "sessionEnded":
      return i18n.t("shell:remoteErrors.connect.sessionEnded");
    case "signInNotSaved":
      return i18n.t("shell:remoteErrors.connect.signInNotSaved");
    case "removeDeviceRefused":
      return i18n.t("shell:remoteErrors.removeDeviceRefused");
    case "noNoiseKey":
      return i18n.t("sidebar:hosts.errors.noNoiseKey", {
        name: error.params.name,
        command: "reind login",
      });
    case "notPairingLink":
      return i18n.t("shell:pairingErrors.notPairingLink");
    case "notPairingLinkOrCode":
      return i18n.t("shell:pairingLinkErrors.notPairingLink");
    case "pairingExpired":
      return i18n.t("shell:pairingErrors.expired");
    case "signInToScan":
      // The hosted app has no scanner: the link was opened, not scanned.
      return i18n.t(
        isHostedWeb() ? "shell:pairingErrors.signInToScanWeb" : "shell:pairingErrors.signInToScan",
      );
    case "signInToType":
      return i18n.t("shell:pairingErrors.signInToType");
    case "otherConnect":
      return i18n.t("shell:pairingErrors.otherConnect", { url: error.params.url });
    case "notApproved":
      return i18n.t("shell:pairingErrors.notApproved", { name: error.params.name });
    case "codesDiffer":
      return i18n.t("shell:pairingErrors.codesDiffer");
    case "deleteSignedOut":
      return i18n.t("shell:remoteErrors.deleteSignedOut");
    case "connectStatus":
      // An HTTP status is a code, not an amount: no digit grouping.
      return i18n.t("shell:remoteErrors.connect.status", { status: String(error.params.status) });
    case "demoMode":
      return i18n.t("shell:demo.unavailable");
  }
}

/**
 * The line a signed-in page shows for the store's error. A failed account
 * read means rein-connect couldn't be reached; a sign-in that could not be
 * saved says so in its own words (ADR-100).
 */
export function signedInErrorText(error: RemoteError, connectUrl: string): string {
  if (error.kind === "signInNotSaved") return remoteErrorText(error);
  return i18n.t("shell:remoteErrors.cantReach", { target: connectUrl });
}

/** A failure the client raises itself; it carries its kind to the store. */
export class RemoteFailure extends Error {
  readonly remote: RemoteError;

  constructor(remote: RemoteError) {
    super(remoteErrorText(remote));
    this.name = "RemoteFailure";
    this.remote = remote;
  }
}

/** The kind of any failure: the client's own, or the text that came with it. */
export function toRemoteError(error: unknown): RemoteError {
  if (error instanceof RemoteFailure) return error.remote;
  const connect = error as ConnectError;
  // Connect's `device_revoked` (DEVICE_REVOKED in connect.ts, spelled out here
  // to keep this module free of a runtime import cycle). Whichever call
  // noticed it, the person sees the same localized explanation. A 409 with the
  // same code is "that device is already revoked" when revoking some other
  // device, which says nothing about this one, so its own text stands.
  if (connect?.code === "device_revoked" && connect.status !== 409) {
    return { kind: "deviceRemoved" };
  }
  return { kind: "sent", text: connect?.hint ?? connect?.message ?? String(error) };
}
