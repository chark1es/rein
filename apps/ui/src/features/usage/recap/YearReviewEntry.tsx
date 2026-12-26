import { Suspense, useState } from "react";
import { useTranslation } from "react-i18next";

import { ChunkBoundary } from "@/components/thread/ChunkBoundary";
import { lazyChunk } from "@/components/thread/lazyChunk";

/** Loaded when first opened: most visits to Usage never need it. */
const dialog = lazyChunk(() =>
  import("./YearReviewDialog").then((module) => module?.YearReviewDialog),
);

/** The way into the year in review, at the end of the Usage page's activity. */
export function YearReviewEntry() {
  const { t } = useTranslation(["usage", "common"]);
  const [open, setOpen] = useState(false);
  return (
    <section
      className="flex flex-wrap items-center gap-x-4 gap-y-2"
      aria-labelledby="q-year-review"
    >
      <div className="min-w-0 flex-1 basis-56">
        <h2 id="q-year-review" className="m-0 text-base font-semibold">
          {t("recap.title")}
        </h2>
        <p className="q-muted m-0 mt-0.5 text-sm">{t("recap.entry")}</p>
      </div>
      <button type="button" className="q-btn secondary" onClick={() => setOpen(true)}>
        {t("recap.open")}
      </button>
      {open ? (
        <ChunkBoundary
          reset={dialog.reset}
          fallback={(retry) => (
            <p role="alert" className="m-0 basis-full text-sm">
              {t("recap.loadFailed")}{" "}
              <button type="button" className="q-link" onClick={retry}>
                {t("common:retry")}
              </button>
            </p>
          )}
        >
          <Suspense fallback={null}>
            <dialog.Component onClose={() => setOpen(false)} />
          </Suspense>
        </ChunkBoundary>
      ) : null}
    </section>
  );
}
