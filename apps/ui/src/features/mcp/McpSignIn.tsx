import { CheckCircle2Icon, KeyRoundIcon } from "lucide-react";
import { type FormEvent, useId, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
import { TwoStepNote, useTwoStep } from "@/components/common/twoStep";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import type { McpServerView, McpSignIn } from "@/gen";
import { useNow } from "@/hooks/use-now";
import { openExternalUrl } from "@/lib/platform/openExternal";
import { finishMcpSignIn, signOutMcpServer, startMcpSignIn } from "./store";

/** How long the daemon waits for a sign-in (`SIGN_IN_TTL`), if its clock is not this device's. */
const SIGN_IN_WAIT_MS = 10 * 60_000;

/** When the link stops working, by this device's clock. */
function endOf(signIn: McpSignIn): number {
  const now = Date.now();
  const end = Date.parse(signIn.expires_at);
  return end > now && end <= now + SIGN_IN_WAIT_MS ? end : now + SIGN_IN_WAIT_MS;
}

/**
 * Signing in to a server that needs OAuth (ADR-265), from any device.
 *
 * The browser ends on an address of the computer the server runs on. There,
 * the sign-in finishes by itself and the row hears of it as a status event;
 * anywhere else the person pastes that address. The field can be opened
 * without starting again: a phone may have reloaded rein while its browser
 * was in front, and the daemon still waits. A sign-in that was declined over
 * there says nothing here, so starting again is always offered.
 */
export function McpSignInCard({ server, host }: { server: McpServerView; host: string }) {
  const { t } = useTranslation(["library", "common"]);
  const [started, setStarted] = useState<{ signIn: McpSignIn; end: number } | null>(null);
  const now = useNow();
  const ranOut = started !== null && now >= started.end;
  const signIn = ranOut ? null : (started?.signIn ?? null);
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
    // The link before stays until there is another: a start that fails leaves
    // the daemon waiting for that one.
    const result = await startMcpSignIn(server.name);
    setBusy(null);
    if (result.ok) {
      setStarted({ signIn: result.signIn, end: endOf(result.signIn) });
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

  const copy = async (link: string) => {
    setError(null);
    try {
      await navigator.clipboard.writeText(link);
      setCopied(true);
    } catch {
      setCopied(false);
      setError(t("mcp.signIn.copyFailed"));
    }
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
                onClick={() => void copy(signIn.authorization_url)}
              >
                <SwapLabel labels={[t("mcp.signIn.copy"), t("common:copied")]} on={copied} />
              </Button>
            </>
          ) : null}
          <Button
            key="start"
            variant={signIn ? "ghost" : "default"}
            disabled={busy !== null}
            onClick={() => void start()}
          >
            <SwapLabel
              labels={[t("mcp.signIn.start"), t("mcp.signIn.starting"), t("mcp.signIn.again")]}
              on={busy === "start" ? 1 : started ? 2 : 0}
            />
          </Button>
          {pasting ? null : (
            <Button variant="ghost" onClick={() => setPasting(true)}>
              {t("mcp.signIn.paste")}
            </Button>
          )}
        </div>
        <p role="status" className={ranOut ? "q-muted mt-2 text-xs" : "sr-only"}>
          {ranOut ? t("mcp.signIn.ranOut") : null}
        </p>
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
                <SwapLabel
                  labels={[t("mcp.signIn.finish"), t("mcp.signIn.finishing")]}
                  on={busy === "finish"}
                />
              </Button>
            </div>
          </form>
        ) : null}
        {error ? (
          <p role="alert" className="q-danger mt-2 text-xs">
            {error}
          </p>
        ) : null}
      </div>
    </section>
  );
}

/** The sign-in a computer holds, and the way out of it. */
export function McpSignedIn({ server, host }: { server: McpServerView; host: string }) {
  const { t } = useTranslation(["library", "common"]);
  const step = useTwoStep<"signOut">(server.id);
  const [busy, setBusy] = useState(false);
  const signOut = async () => {
    setBusy(true);
    await signOutMcpServer(server.name);
    setBusy(false);
  };
  return (
    <div className="mcp-field">
      <dt>{t("mcp.signIn.title")}</dt>
      <dd className="flex flex-wrap items-center gap-2">
        <CheckCircle2Icon className="q-icon s14" aria-hidden />
        <span className="min-w-0 grow">{t("mcp.signIn.signedIn", { host })}</span>
        {step.armed ? (
          <Button key="cancel" size="sm" variant="ghost" {...step.cancel}>
            {t("common:cancel")}
          </Button>
        ) : null}
        <Button
          key="signOut"
          size="sm"
          variant={step.armed ? "destructive" : "secondary"}
          disabled={busy}
          {...step.button("signOut", () => void signOut())}
        >
          {t(step.armed ? "mcp.signIn.confirmSignOut" : "mcp.signIn.signOut")}
        </Button>
        <TwoStepNote id={step.noteId("signOut")} className="q-muted m-0 basis-full text-xs">
          {step.armed ? t("mcp.signIn.signOutEffect", { host, name: server.name }) : null}
        </TwoStepNote>
      </dd>
    </div>
  );
}
