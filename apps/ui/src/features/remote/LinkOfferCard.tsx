import { useId, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";

import { i18n } from "@/lib/i18n";
import {
  currentLinkOffer,
  dismissLinkOffer,
  type LinkOffer,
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

/** The person said yes: the offer goes through the same hand-off as a scanned QR. */
async function accept(offer: LinkOffer): Promise<void> {
  const taken = takeLinkOffer(offer);
  if (taken === null) return;
  try {
    await applyAddInput({ kind: taken.kind, raw: taken.raw });
  } catch (error) {
    pushToast({
      variant: "error",
      title: i18n.t("shell:pairingLinkErrors.linkFailed"),
      description: linkErrorText(error),
    });
  }
}

function OfferCard({
  offer,
  title,
  rows,
  relation,
  action,
}: {
  offer: LinkOffer;
  title: string;
  rows: Array<{ label: string; value: string }>;
  relation: string;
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

function DirectOffer({ offer }: { offer: Extract<LinkOffer, { kind: "direct" }> }) {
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
      action={t("add.offer.connect", { host })}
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
  const name = known?.name ?? offer.machineId;
  const server = addressHost(offer.relay);
  const relation = !signedIn
    ? t("add.offer.signInFirst", { server })
    : offer.relay.replace(/\/+$/, "") !== connectUrl.replace(/\/+$/, "")
      ? t("add.offer.otherServer", { current: addressHost(connectUrl) })
      : known
        ? t("add.offer.knownMachine")
        : t("add.offer.newMachine");
  return (
    <OfferCard
      offer={offer}
      title={t("add.offer.connectTitle", { name })}
      rows={[{ label: t("add.offer.server"), value: server }]}
      relation={relation}
      action={t("add.offer.pair", { name })}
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
  return offer.kind === "direct" ? <DirectOffer offer={offer} /> : <ConnectOffer offer={offer} />;
}
