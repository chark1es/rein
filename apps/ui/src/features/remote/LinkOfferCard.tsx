import { TriangleAlertIcon } from "lucide-react";
import { useId, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";

import { directComputerInUse } from "@/lib/client/secure";
import { i18n } from "@/lib/i18n";
import {
  acceptDaemonLink,
  browserWayIn,
  type DaemonLinkOffer,
  sameWayIn,
} from "@/lib/platform/daemonLink";
import {
  currentLinkOffer,
  type DirectLinkOffer,
  directLinkOffer,
  dismissLinkOffer,
  type LinkOffer,
  replaceLinkOffer,
  subscribeLinkOffer,
  takeLinkOffer,
} from "@/lib/platform/linkOffer";
import { linkErrorText } from "@/lib/platform/pairingUrl";
import { pushToast } from "@/lib/store/appStore";
import { applyAddInput } from "./addComputer";
import { useRemote } from "./remoteStore";

/** `host:port` of an address as a link or a pin writes it, else the text itself. */
export function addressHost(address: string): string {
  try {
    const url = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(address) ? address : `ws://${address}`);
    return url.host || address;
  } catch {
    return address;
  }
}

/**
 * The person said yes: the offer goes through the same hand-off as a scanned
 * QR. A direct offer is measured again first: if the direct computer in use
 * changed since it was drawn (another pairing took over, or one was
 * forgotten), the card is redrawn with the new facts and waits for a fresh
 * yes instead of replacing a computer the person was never told about. A
 * daemon offer likewise, when the direct pairing or the rein-connect
 * computer in front it gives way to changed.
 */
async function accept(offer: LinkOffer): Promise<void> {
  if (offer.kind === "direct") {
    const inUse = await directComputerInUse();
    if ((inUse?.daemonPublic ?? null) !== offer.inUse) {
      replaceLinkOffer(offer, directLinkOffer(linkOf(offer), inUse, true));
      return;
    }
  }
  if (offer.kind === "daemon") {
    const wayIn = await browserWayIn();
    if (!sameWayIn(wayIn, offer.replaces)) {
      replaceLinkOffer(offer, { ...offer, replaces: wayIn, changed: true });
      return;
    }
  }
  const taken = takeLinkOffer(offer);
  if (taken === null) return;
  try {
    if (taken.kind === "daemon") await acceptDaemonLink(taken);
    else await applyAddInput({ kind: taken.kind, raw: taken.raw });
  } catch (error) {
    pushToast({
      variant: "error",
      title: i18n.t("shell:pairingLinkErrors.linkFailed"),
      description: linkErrorText(error),
    });
  }
}

function linkOf(offer: DirectLinkOffer) {
  return {
    raw: offer.raw,
    endpoint: offer.address,
    label: offer.label,
    daemonPublic: offer.daemonPublic,
  };
}

function OfferCard({
  offer,
  title,
  rows,
  relation,
  changed = false,
  warning = null,
  notes = [],
  action,
}: {
  offer: LinkOffer;
  title: string;
  rows: Array<{ label: string; value: string }>;
  relation: string;
  changed?: boolean;
  /** A risk the person must read before saying yes. */
  warning?: string | null;
  /** What a yes takes the place of, said before the relation. */
  notes?: string[];
  action: string;
}) {
  const { t } = useTranslation("pairing");
  const titleId = useId();
  return (
    <section className="q-ac-note lead q-ac-offer" aria-labelledby={titleId}>
      <div className="q-ac-note-head">
        <h3 id={titleId}>{title}</h3>
      </div>
      <dl className="q-ac-offer-rows">
        {rows.map((row) => (
          <div key={row.label}>
            <dt>{row.label}</dt>
            <dd className="q-mono">{row.value}</dd>
          </div>
        ))}
      </dl>
      {changed ? (
        <p className="q-ac-note-body" role="status">
          {t("add.offer.changed")}
        </p>
      ) : null}
      {warning ? (
        <p className="q-ac-offer-warning" role="alert">
          <TriangleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          <span>{warning}</span>
        </p>
      ) : null}
      {notes.map((note) => (
        <p key={note} className="q-ac-note-body">
          {note}
        </p>
      ))}
      <p className="q-ac-note-body">{relation}</p>
      <p className="q-ac-note-body">{t("add.offer.caution")}</p>
      <div className="q-ac-note-acts">
        <button type="button" className="q-btn primary" onClick={() => void accept(offer)}>
          {action}
        </button>
        <button type="button" className="q-btn ghost" onClick={dismissLinkOffer}>
          {t("add.offer.dismiss")}
        </button>
      </div>
    </section>
  );
}

function DirectOffer({ offer }: { offer: DirectLinkOffer }) {
  const { t } = useTranslation("pairing");
  const host = addressHost(offer.address);
  const rows = [{ label: t("add.offer.address"), value: offer.address }];
  if (offer.label) rows.push({ label: t("add.offer.label"), value: offer.label });
  const relation = offer.known
    ? t("add.offer.knownDirect")
    : offer.replaces
      ? t("add.offer.replacesDirect", {
          host: offer.replaces.label || addressHost(offer.replaces.endpoint),
        })
      : t("add.offer.newDirect");
  return (
    <OfferCard
      offer={offer}
      title={t("add.offer.directTitle", { host })}
      rows={rows}
      relation={relation}
      changed={offer.changed}
      action={t("add.offer.connect")}
    />
  );
}

function ConnectOffer({ offer }: { offer: Extract<LinkOffer, { kind: "connect" }> }) {
  const { t } = useTranslation("pairing");
  const signedIn = useRemote((state) => state.user !== null);
  const connectUrl = useRemote((state) => state.connectUrl);
  const known = useRemote((state) =>
    [...state.machines, ...state.linkedMachines].find((machine) => machine.id === offer.machineId),
  );
  const server = addressHost(offer.relay);
  const relation = !signedIn
    ? t("add.offer.signInFirst", { server })
    : offer.relay.replace(/\/+$/, "") !== connectUrl.replace(/\/+$/, "")
      ? t("add.offer.otherServer", { current: addressHost(connectUrl) })
      : known
        ? t("add.offer.knownMachine")
        : t("add.offer.newMachine");
  // A computer on the account goes by its own name. Otherwise the only name
  // is the link's `m=`, written by whoever made the link: it stays a labelled
  // row, never the title or the button.
  const rows = [{ label: t("add.offer.server"), value: server }];
  if (!known) rows.push({ label: t("add.offer.machine"), value: offer.machineId });
  return (
    <OfferCard
      offer={offer}
      title={
        known
          ? t("add.offer.connectTitle", { name: known.name })
          : t("add.offer.connectTitleServer", { server })
      }
      rows={rows}
      relation={relation}
      action={t("add.offer.pairAction")}
    />
  );
}

/**
 * A browser tab opened with `?daemon=` / `?token=` (ADR-230). The title and
 * the address row name the daemon in full; plain `ws://` off this computer
 * is called out, since anyone on the way can read it. The token is never
 * shown, only whether the link brings one.
 */
function DaemonOffer({ offer }: { offer: DaemonLinkOffer }) {
  const { t } = useTranslation("pairing");
  const rows = [{ label: t("add.offer.address"), value: offer.daemon }];
  // What boot dials before this daemon gives way on a yes: named in a row
  // and said in full, so the yes covers what really changes.
  const { remote, direct } = offer.replaces;
  const directName = direct
    ? direct.label || (direct.endpoint && addressHost(direct.endpoint))
    : "";
  const notes: string[] = [];
  if (remote) {
    rows.push({ label: t("add.offer.inFront"), value: remote.name });
    notes.push(t("add.offer.daemonReplacesRemote", { name: remote.name }));
  }
  if (direct) {
    if (directName) rows.push({ label: t("add.offer.pairedDirectly"), value: directName });
    notes.push(
      directName
        ? t("add.offer.daemonReplacesDirect", { name: directName })
        : t("add.offer.daemonReplacesDirectUnnamed"),
    );
  }
  const relation =
    notes.length > 0
      ? offer.usesSavedToken
        ? t("add.offer.daemonSavedToken")
        : offer.replacesSavedToken
          ? t("add.offer.daemonBringsReplacingToken")
          : offer.token === null
            ? t("add.offer.daemonBringsNoToken")
            : t("add.offer.daemonBringsToken")
      : offer.tokenOnly
        ? t("add.offer.daemonTokenReplaces")
        : offer.usesSavedToken
          ? t("add.offer.daemonBackToDefault", { current: offer.current })
          : offer.token === null
            ? t("add.offer.daemonReplacesNoToken", { current: offer.current })
            : t("add.offer.daemonReplaces", { current: offer.current });
  return (
    <OfferCard
      offer={offer}
      title={
        offer.tokenOnly
          ? t("add.offer.daemonTokenTitle", { host: offer.host })
          : t("add.offer.daemonTitle", { host: offer.host })
      }
      rows={rows}
      relation={relation}
      notes={notes}
      changed={offer.changed ?? false}
      warning={offer.plaintextRemote ? t("add.offer.daemonPlaintext", { host: offer.host }) : null}
      action={t("add.offer.connect")}
    />
  );
}

/**
 * A pairing link opened from outside the app, waiting for a yes (ADR-230). It
 * names the computer and where it is, says whether it is new or takes the
 * place of one, and acts only on the person's tap. "Don't connect" forgets
 * the link; until either, nothing has changed.
 */
export function LinkOfferCard() {
  const offer = useSyncExternalStore(subscribeLinkOffer, currentLinkOffer, currentLinkOffer);
  if (offer === null) return null;
  // Keyed by all it says: the button that accepts one link is never the next one's,
  // nor the same link's once it would replace another computer.
  const key = JSON.stringify(offer);
  if (offer.kind === "direct") return <DirectOffer key={key} offer={offer} />;
  if (offer.kind === "daemon") return <DaemonOffer key={key} offer={offer} />;
  return <ConnectOffer key={key} offer={offer} />;
}
