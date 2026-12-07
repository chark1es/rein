import { DownloadIcon, LaptopIcon, PlusIcon } from "lucide-react";
import { useTranslation } from "react-i18next";
import { isHostedWeb } from "@/lib/platform/hosted";
import { ADD_COMPUTER_ROUTE } from "@/lib/router";
import { navigate } from "@/lib/store/appStore";

/**
 * The phone's home with no computer to connect to (ADR-083). It is the whole
 * first run, as in T3 Code: no wizard, no error, one way forward. The phone
 * inbox shows it, and so does the wide layout a rotated phone or a tablet
 * gets, in place of the empty detail pane.
 *
 * The hosted web app (ADR-098) shows it too: it has no daemon of its own.
 * There the way forward is a computer running rein, signed in to this
 * account, so it also links to the website's downloads, which the relay that
 * serves the app serves at `/`.
 */
export function NoComputer() {
  const { t } = useTranslation("sidebar");
  const hosted = isHostedWeb();
  return (
    <section className="q-home-empty" aria-labelledby="no-computer-title">
      <span className="q-home-empty-ic" aria-hidden>
        <LaptopIcon className="q-icon s20" strokeWidth={1.5} />
      </span>
      <h2 id="no-computer-title" className="q-home-empty-title">
        {t("noComputer.title")}
      </h2>
      <p className="q-home-empty-body">{hosted ? t("noComputer.bodyWeb") : t("noComputer.body")}</p>
      <button
        type="button"
        className="q-btn primary lg q-home-empty-act"
        onClick={() => navigate(ADD_COMPUTER_ROUTE)}
      >
        <PlusIcon className="q-icon" strokeWidth={1.75} aria-hidden />
        {t("noComputer.add")}
      </button>
      {hosted ? (
        <a
          className="q-btn ghost lg q-home-empty-alt"
          href="/#download"
          target="_blank"
          rel="noopener noreferrer"
        >
          <DownloadIcon className="q-icon" strokeWidth={1.75} aria-hidden />
          {t("noComputer.download")}
        </a>
      ) : null}
    </section>
  );
}
