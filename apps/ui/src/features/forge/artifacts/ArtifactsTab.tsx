import "@/styles/panels.css";
import "@/styles/viewParts.css";

import { ArrowLeftIcon, ExternalLinkIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { PreviewFailure, PreviewFrame } from "@/features/preview/PreviewPanel";
import type {
  ForgeArtifact,
  ForgeArtifactContents,
  ForgeArtifacts,
  ForgeCommit,
  ForgeRepoRef,
} from "@/gen";
import { formatDateTime, formatNumber } from "@/lib/i18n";
import { useBackLayer } from "@/lib/platform/backStack";
import { usePrApi } from "../route/usePrRoute";
import { forgeLabel, type PrArtifactRef, shortSha } from "../store";
import { useArtifactPage } from "./useArtifactPage";
import "./artifacts.css";

export type ArtifactsTabProps = {
  repo: ForgeRepoRef;
  number: number;
  /** The account the page acts with; null leaves the choice to the daemon. */
  accountId: string | null;
  /** The head commit, as the page last read it. */
  head: string | null;
  /** The pull request's commits, oldest first, as far as they were read. */
  commits: ForgeCommit[];
};

/** "2.4 MB", in the active language. */
function size(bytes: number): string {
  const [value, unit] =
    bytes < 1_000
      ? [bytes, "byte"]
      : bytes < 1_000_000
        ? [bytes / 1_000, "kilobyte"]
        : [bytes / 1_000_000, "megabyte"];
  return formatNumber(value, { style: "unit", unit, maximumFractionDigits: 1 });
}

function message(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

function Failed({
  title,
  detail,
  onRetry,
}: {
  title: string;
  detail: string;
  onRetry: () => void;
}) {
  const { t } = useTranslation("common");
  return (
    <div className="q-empty" role="alert">
      <h3>{title}</h3>
      <p>{detail}</p>
      <button type="button" className="q-btn secondary" onClick={onRetry}>
        {t("retry")}
      </button>
    </div>
  );
}

function Loading({ label }: { label: string }) {
  return (
    <LoadingState label={label}>
      {["52%", "38%", "46%"].map((width) => (
        <div className="q-pr-art-row" key={width}>
          <span className="grow">
            <Skeleton width={width} height={10} />
          </span>
          <Skeleton width={56} height={10} />
        </div>
      ))}
    </LoadingState>
  );
}

/**
 * The files CI made for one commit of the pull request. An HTML page in one
 * opens here, in a sandbox without network access.
 */
export function ArtifactsTab({ repo, number, accountId, head, commits }: ArtifactsTabProps) {
  const { t } = useTranslation("pullRequests");
  const api = usePrApi();
  // Null follows the head, also after a push.
  const [picked, setPicked] = useState<string | null>(null);
  const [listed, setListed] = useState<ForgeArtifacts | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [nonce, setNonce] = useState(0);
  const [open, setOpen] = useState<{ artifact: ForgeArtifact; ref: PrArtifactRef } | null>(null);
  const revision = picked ?? head;
  useBackLayer(open !== null, () => setOpen(null));

  useEffect(() => {
    void nonce;
    let cancelled = false;
    setListed(null);
    setError(null);
    api()
      .prArtifacts(repo, number, accountId, revision)
      .then((next) => {
        if (!cancelled) setListed(next);
      })
      .catch((cause: unknown) => {
        if (!cancelled) setError(message(cause));
      });
    return () => {
      cancelled = true;
    };
  }, [api, repo, number, accountId, revision, nonce]);

  if (open) {
    return (
      <ArtifactView
        key={`${open.ref.revision} ${open.ref.artifactId}`}
        artifact={open.artifact}
        artifactRef={open.ref}
        onBack={() => setOpen(null)}
      />
    );
  }

  const options = commits
    .map((commit) => ({ value: commit.sha, label: `${shortSha(commit.sha)} ${commit.title}` }))
    .reverse();
  return (
    <div>
      {options.length > 1 ? (
        <div className="q-pr-art-head">
          <ChipSelect
            label={t("artifacts.commit")}
            value={revision ?? ""}
            options={options}
            onChange={(next) => setPicked(next === head ? null : next)}
          />
        </div>
      ) : null}
      {error !== null ? (
        <Failed
          title={t("artifacts.failed")}
          detail={error}
          onRetry={() => setNonce((value) => value + 1)}
        />
      ) : !listed ? (
        <Loading label={t("artifacts.loading")} />
      ) : listed.artifacts.length === 0 ? (
        <div className="q-empty">
          <h3>{t("artifacts.none")}</h3>
          <p>{t("artifacts.noneBody")}</p>
        </div>
      ) : (
        listed.artifacts.map((artifact) => (
          <div className="q-pr-art-row" key={artifact.artifact_id}>
            <div className="grow">
              <div className="q-pr-art-name">{artifact.name}</div>
              <div className="q-pr-art-meta">
                {[
                  artifact.source,
                  artifact.size_bytes === null ? null : size(artifact.size_bytes),
                  artifact.expired
                    ? t("artifacts.expired")
                    : artifact.expires_at
                      ? t("artifacts.expires", {
                          date: formatDateTime(artifact.expires_at, { dateStyle: "medium" }),
                        })
                      : null,
                ]
                  .filter(Boolean)
                  .join(" · ")}
              </div>
            </div>
            <RunLink artifact={artifact} forge={forgeLabel(repo.forge)} />
            {artifact.expired ? null : (
              <button
                type="button"
                className="q-btn secondary"
                aria-label={t("artifacts.openNamed", { name: artifact.name })}
                onClick={() =>
                  setOpen({
                    artifact,
                    ref: {
                      repo,
                      number,
                      accountId,
                      revision: listed.revision,
                      artifactId: artifact.artifact_id,
                    },
                  })
                }
              >
                {t("artifacts.open")}
              </button>
            )}
          </div>
        ))
      )}
      {listed?.truncated ? (
        <p className="q-pr-art-note">
          {t("artifacts.truncated", { forge: forgeLabel(repo.forge) })}
        </p>
      ) : null}
    </div>
  );
}

/** The run on the forge's website, where the whole archive can be downloaded. */
function RunLink({ artifact, forge }: { artifact: ForgeArtifact; forge: string }) {
  const { t } = useTranslation("pullRequests");
  if (!artifact.web_url) return null;
  return (
    <a
      className="q-btn ghost"
      href={artifact.web_url}
      target="_blank"
      rel="noopener noreferrer"
      aria-label={t("artifacts.runOf", { name: artifact.name, forge })}
    >
      <ExternalLinkIcon className="q-icon s14" aria-hidden />
      {t("artifacts.run")}
    </a>
  );
}

/** One artifact: its files, and the page picked among them. */
function ArtifactView({
  artifact,
  artifactRef,
  onBack,
}: {
  artifact: ForgeArtifact;
  artifactRef: PrArtifactRef;
  onBack: () => void;
}) {
  const { t } = useTranslation("pullRequests");
  const api = usePrApi();
  const [contents, setContents] = useState<ForgeArtifactContents | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [nonce, setNonce] = useState(0);
  const [path, setPath] = useState<string | null>(null);

  useEffect(() => {
    void nonce;
    let cancelled = false;
    setError(null);
    api()
      .openPrArtifact(artifactRef)
      .then((next) => {
        if (cancelled) return;
        setContents(next);
        // Pages come first, the likeliest start page before the others.
        const first = next.entries[0];
        setPath(first?.previewable ? first.path : null);
      })
      .catch((cause: unknown) => {
        if (!cancelled) setError(message(cause));
      });
    return () => {
      cancelled = true;
    };
  }, [api, artifactRef, nonce]);

  return (
    <div>
      <div className="q-pr-art-head">
        <button type="button" className="q-btn ghost" onClick={onBack}>
          <ArrowLeftIcon className="q-icon s14" aria-hidden />
          {t("artifacts.back")}
        </button>
        <b className="grow q-pr-art-name">{artifact.name}</b>
        <RunLink artifact={artifact} forge={forgeLabel(artifactRef.repo.forge)} />
      </div>
      {error !== null ? (
        <Failed
          title={t("artifacts.openFailed")}
          detail={error}
          onRetry={() => setNonce((value) => value + 1)}
        />
      ) : !contents ? (
        <Loading label={t("artifacts.opening")} />
      ) : (
        <>
          <ul className="q-pr-art-files" aria-label={t("artifacts.files")}>
            {contents.entries.map((entry) => (
              <li key={entry.path}>
                {entry.previewable ? (
                  <button
                    type="button"
                    className="q-link grow"
                    aria-current={entry.path === path}
                    onClick={() => setPath(entry.path)}
                  >
                    {entry.path}
                  </button>
                ) : (
                  <span className="grow">{entry.path}</span>
                )}
                <span className="q-faint">{size(entry.size_bytes)}</span>
              </li>
            ))}
          </ul>
          {contents.total > contents.entries.length ? (
            <p className="q-pr-art-meta">
              {t("artifacts.filesMore", {
                shown: formatNumber(contents.entries.length),
                total: formatNumber(contents.total),
              })}
            </p>
          ) : null}
          {path === null ? (
            <div className="q-empty">
              <h3>{t("artifacts.noPages")}</h3>
              <p>{t("artifacts.noPagesBody")}</p>
            </div>
          ) : (
            <ArtifactPage artifactRef={artifactRef} path={path} />
          )}
        </>
      )}
    </div>
  );
}

function ArtifactPage({ artifactRef, path }: { artifactRef: PrArtifactRef; path: string }) {
  const { t } = useTranslation(["pullRequests", "preview"]);
  const { page, reload } = useArtifactPage(usePrApi(), artifactRef, path);
  const missing = page?.document?.missing.length ?? 0;
  return (
    <>
      <div className="q-pr-art-frame">
        {!page ? (
          <LoadingState label={t("preview:loading")} bodyClassName="q-pv-state">
            <Skeleton width="44%" height={10} />
          </LoadingState>
        ) : page.document ? (
          <PreviewFrame
            srcdoc={page.document.srcdoc}
            url={page.document.frameUrl}
            token={page.document.token}
            title={t("preview:frameTitle", { name: path })}
            capabilities={page.capabilities}
            onReload={reload}
          />
        ) : page.failure ? (
          <PreviewFailure failure={page.failure} onReload={reload} />
        ) : null}
      </div>
      <p className="q-pr-art-note">
        {t("artifacts.sandboxed")}
        {missing > 0 ? ` ${t("artifacts.missing", { count: missing })}` : null}
      </p>
    </>
  );
}
