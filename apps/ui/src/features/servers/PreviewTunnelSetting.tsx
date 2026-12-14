/**
 * Settings → Sharing & access → Preview tunnel (ADR-158): whether this
 * computer lets other devices open the dev servers its threads start. The
 * daemon owns the setting; off refuses new tunnels and closes open ones.
 */

import { useEffect, useReducer, useState } from "react";
import { useTranslation } from "react-i18next";
import { Switch } from "@/components/ui/switch";
import type { PreviewTunnelSettings, ResponseBody } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { getClient, onClientChange } from "@/lib/store/appStore";

type Loaded = { settings: PreviewTunnelSettings; editable: boolean };

export function PreviewTunnelSetting() {
  const { t } = useTranslation("settings");
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Whether the daemon tunnels is known only after its hello, which may come
  // after this mounts (just after launch, or during a reconnect); a new
  // client for another computer may answer differently.
  const [, rerender] = useReducer((count: number) => count + 1, 0);
  const client = getClient();
  const supported = client.localServers;
  useEffect(() => {
    const offReady = client.onReady(rerender);
    const offStatus = client.onStatus(rerender);
    const offClient = onClientChange(rerender);
    return () => {
      offReady();
      offStatus();
      offClient();
    };
  }, [client]);

  useEffect(() => {
    if (!supported) return;
    let alive = true;
    void client
      .request({ type: "local_servers", request: { type: "get_settings" } })
      .then((answer) => {
        const body = answer as ResponseBody;
        if (alive && body.type === "preview_tunnel_settings") {
          setLoaded({ settings: body.settings, editable: body.editable });
        }
      })
      .catch((caught) => {
        if (alive) setError(errorWords(toProtoError(caught)).message);
      });
    return () => {
      alive = false;
    };
  }, [client, supported]);

  if (!supported) return null;

  const enabled = loaded?.settings.enabled ?? true;
  const change = async (next: boolean) => {
    setBusy(true);
    setError(null);
    // Moved at once; put back if the daemon refuses.
    setLoaded((current) => (current ? { ...current, settings: { enabled: next } } : current));
    try {
      const answer = (await client.request({
        type: "local_servers",
        request: { type: "set_tunnel_enabled", enabled: next },
      })) as ResponseBody;
      if (answer.type === "preview_tunnel_settings") {
        setLoaded({ settings: answer.settings, editable: answer.editable });
      }
    } catch (caught) {
      setLoaded((current) => (current ? { ...current, settings: { enabled: !next } } : current));
      setError(errorWords(toProtoError(caught)).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="q-group">
      <h2>{t("access.previewTunnel.title")}</h2>
      <p className="q-faint" style={{ marginTop: -4, marginBottom: 12 }}>
        {t("access.previewTunnel.hint")}
      </p>
      <div className="q-field">
        <div className="lab" style={{ flex: 1 }}>
          <div className="t">{t("access.previewTunnel.label")}</div>
          <div className="s">
            {enabled ? t("access.previewTunnel.on") : t("access.previewTunnel.off")}
          </div>
          {loaded && !loaded.editable ? (
            <div className="q-faint" style={{ fontSize: 12 }}>
              {t("access.previewTunnel.adminOnly")}
            </div>
          ) : null}
          {error ? (
            <div className="q-faint" role="alert" style={{ fontSize: 12 }}>
              {error}
            </div>
          ) : null}
        </div>
        <div className="ctl" style={{ flex: "0 1 auto", justifyContent: "flex-end" }}>
          <Switch
            checked={enabled}
            aria-label={t("access.previewTunnel.label")}
            disabled={busy || !loaded || !loaded.editable}
            onCheckedChange={() => void change(!enabled)}
          />
        </div>
      </div>
    </div>
  );
}
