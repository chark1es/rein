import { CheckCircle2Icon, KeyRoundIcon } from "lucide-react";
import { type FormEvent, useId, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import type { McpServerView, McpSignIn } from "@/gen";
import { openExternalUrl } from "@/lib/platform/openExternal";
import { finishMcpSignIn, signOutMcpServer, startMcpSignIn } from "./store";

/**
 * Signing in to a server that needs OAuth (ADR-265), from any device.
 *
 * The browser ends on an address of the computer the server runs on. There,
 * the sign-in finishes by itself and the row hears of it as a status event;
 * anywhere else the person pastes that address. The field can be opened
 * without starting again: a phone may have reloaded rein while its browser
 * was in front, and the daemon still waits.
 */
export function McpSignInCard({ server, host }: { server: McpServerView; host: string }) {
  const { t } = useTranslation(["library", "common"]);
  const [signIn, setSignIn] = useState<McpSignIn | null>(null);
  const [pasting, setPasting] = useState(false);
  const [address, setAddress] = useState("");
  const [busy, setBusy] = useState<"start" | "finish" | null>(null);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const field = useId();
  const hint = useId();

  const start = async () => {
    setBusy("start");
    setError(null);
    setCopied(false);
    const result = await startMcpSignIn(server.name);
    setBusy(null);
    if (result.ok) {
      setSignIn(result.signIn);
      setPasting(true);
      setAddress("");
    } else setError(result.message);
  };

  const finish = async (event: FormEvent) => {
    event.preventDefault();
    if (!address.trim() || busy) return;
    setBusy("finish");
    setError(null);
    const message = await finishMcpSignIn(server.name, address);
    setBusy(null);
    // The address stays in the field: a bad copy is fixed there.
    if (message !== null) setError(message);
  };

  return (
    <section className="mcp-sign-in" aria-label={t("mcp.signIn.title")}>
      <KeyRoundIcon className="q-icon q-warn" aria-hidden />
      <div className="grow min-w-0">
        <div className="font-medium">
          {signIn ? (
            <Trans
              t={t}
              i18nKey="mcp.signIn.at"
              values={{ site: signIn.host }}
              components={{ b: <b className="q-mono break-all" /> }}
            />
          ) : (
            t("mcp.signIn.needed", { name: server.name })
          )}
        </div>
        <div className="mt-2 flex flex-wrap gap-1.5">
          {signIn ? (
            <>
              <Button onClick={() => void openExternalUrl(signIn.authorization_url)}>
                {t("mcp.signIn.open")}
              </Button>
              <Button
                variant="secondary"
                disabled={!navigator.clipboard}
                onClick={() =>
                  void navigator.clipboard
                    .writeText(signIn.authorization_url)
                    .then(() => setCopied(true))
                }
              >
                {copied ? t("common:copied") : t("mcp.signIn.copy")}
              </Button>
            </>
          ) : (
            <>
              <Button disabled={busy !== null} onClick={() => void start()}>
                {busy === "start" ? t("mcp.signIn.starting") : t("mcp.signIn.start")}
              </Button>
              {pasting ? null : (
                <Button variant="ghost" onClick={() => setPasting(true)}>
                  {t("mcp.signIn.paste")}
                </Button>
              )}
            </>
          )}
        </div>
        {pasting ? (
          <form className="mt-3" onSubmit={(event) => void finish(event)}>
            <p id={hint} className="q-muted text-xs">
              {t("mcp.signIn.back", { host })}
            </p>
            <label htmlFor={field} className="sr-only">
              {t("mcp.signIn.address")}
            </label>
            <div className="mt-1.5 flex gap-1.5">
              <Input
                id={field}
                className="min-w-0 flex-1"
                value={address}
                placeholder={t("mcp.signIn.address")}
                aria-describedby={hint}
                autoCapitalize="none"
                autoComplete="off"
                autoCorrect="off"
                inputMode="url"
                spellCheck={false}
                onChange={(event) => setAddress(event.target.value)}
              />
              <Button type="submit" variant="secondary" disabled={!address.trim() || busy !== null}>
                {busy === "finish" ? t("mcp.signIn.finishing") : t("mcp.signIn.finish")}
              </Button>
            </div>
          </form>
        ) : null}
        {error ? (
          <p role="alert" className="q-danger mt-2 text-xs">
            {error}
          </p>
        ) : null}
        {signIn && error ? (
          <Button
            variant="ghost"
            className="mt-1"
            disabled={busy !== null}
            onClick={() => void start()}
          >
            {t("mcp.signIn.again")}
          </Button>
        ) : null}
      </div>
    </section>
  );
}

/** The sign-in a computer holds, and the way out of it. */
export function McpSignedIn({ server, host }: { server: McpServerView; host: string }) {
  const { t } = useTranslation(["library", "common"]);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const signOut = async () => {
    setBusy(true);
    await signOutMcpServer(server.name);
    setBusy(false);
    setConfirming(false);
  };
  return (
    <div className="mcp-field">
      <dt>{t("mcp.signIn.title")}</dt>
      <dd className="flex flex-wrap items-center gap-2">
        <CheckCircle2Icon className="q-icon s14" aria-hidden />
        <span className="min-w-0 grow">{t("mcp.signIn.signedIn", { host })}</span>
        {confirming ? (
          <Button size="sm" variant="ghost" onClick={() => setConfirming(false)}>
            {t("common:cancel")}
          </Button>
        ) : null}
        <Button
          size="sm"
          variant={confirming ? "destructive" : "secondary"}
          disabled={busy}
          onClick={() => (confirming ? void signOut() : setConfirming(true))}
        >
          {t(confirming ? "mcp.signIn.confirmSignOut" : "mcp.signIn.signOut")}
        </Button>
      </dd>
    </div>
  );
}
