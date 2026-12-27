// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@/lib/store/appStore", () => ({ navigate: vi.fn() }));

import { pairMachine, remoteStore } from "@/features/remote/remoteStore";
import { ensureNamespaces, i18n, setLocalePreference } from "@/lib/i18n";
import { navigate } from "@/lib/store/appStore";

import { PairingPage } from "./PairingPage";

await ensureNamespaces(["pairing", "settings"]);

const initial = remoteStore.getState();

afterEach(async () => {
  cleanup();
  remoteStore.setState(initial);
  await act(() => setLocalePreference("system"));
  window.localStorage.clear();
});

function sasState(waiting: boolean) {
  remoteStore.setState({
    ...initial,
    sasConfirm: {
      sas: "1234 5678 9012",
      machineName: "atlas",
      method: "qr",
      waiting,
      attempt: 1,
      active: {
        connectUrl: "https://relay.test",
        machineId: "atlas",
        machineName: "atlas",
        daemonNoiseKey: "00".repeat(32),
        addresses: [],
        online: true,
        relay: true,
      },
    },
  });
}

describe("Back from the code check (ADR-083)", () => {
  it("leaves without deciding anything: the code stays pending and nothing is revoked", () => {
    sasState(false);
    const pending = remoteStore.getState().sasConfirm;
    // Opened by a link, with nothing behind it in this page's history.
    window.history.replaceState(null, "", "/pairing");
    render(<PairingPage />);
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(navigate).toHaveBeenCalledWith(
      { kind: "placeholder", surface: "add", path: "/add" },
      { replace: true },
    );
    expect(remoteStore.getState().sasConfirm).toBe(pending);
    expect(remoteStore.getState().error).toBeNull();
  });

  it("is there while the host decides too", () => {
    sasState(true);
    render(<PairingPage />);
    expect(screen.getByRole("button", { name: "Back" })).toBeTruthy();
  });
});

describe("Pairing page", () => {
  it("reads the same in English as before", () => {
    render(<PairingPage />);
    expect(screen.getByRole("main", { name: "Pair a host" })).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Scan a pairing code" })).toBeTruthy();
    expect(screen.getByRole("textbox", { name: "Pairing code" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Pair with code" })).toBeTruthy();
    expect(screen.getByText("Codes work once and expire in 5 minutes")).toBeTruthy();
    expect(
      screen.getByText(
        "Credentials stay on the host. You can revoke this phone from any other device.",
      ),
    ).toBeTruthy();
  });

  it("switches language in place, code shape and product names untouched", async () => {
    render(<PairingPage />);
    await act(() => setLocalePreference("es"));
    expect(screen.getByRole("main", { name: "Vincular un host" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Vincular con código" })).toBeTruthy();
    expect(screen.getByText("Los códigos sirven una vez y caducan en 5 minutos")).toBeTruthy();
    expect(screen.getByText("Inicia sesión en rein-connect antes de vincular")).toBeTruthy();
    const input = screen.getByRole("textbox", { name: "Código de vinculación" });
    expect(input.getAttribute("placeholder")).toBe("ABCD-EFGH");

    await act(() => setLocalePreference("ja"));
    expect(screen.getByRole("main", { name: "ホストとペアリング" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "コードでペアリング" })).toBeTruthy();
    expect(screen.queryByText(/Pair with code/)).toBeNull();
  });

  it("names a linked host's scopes with Settings' words, in the active language", async () => {
    await act(() => setLocalePreference("es"));
    const expires = Math.floor((Date.now() + 10 * 60_000) / 1_000);
    // Signed out, so the claim stops at once and keeps the link for the page.
    await act(async () => {
      await pairMachine(
        `rein://pair?c=https://relay.test&m=atlas&k=bW9jay1ub2lzZS1rZXktZm9yLWRlbW8tcGFpcmluZyE&p=view,terminal&e=${expires}`,
      );
    });
    render(<PairingPage />);

    expect(screen.getByRole("main", { name: "Vincular con atlas" })).toBeTruthy();
    expect(screen.getByText("Ver hilos")).toBeTruthy();
    expect(screen.getByText("Siempre incluido")).toBeTruthy();
    expect(screen.getByText("Escribir en shells de atlas")).toBeTruthy();
    expect(screen.getByText("Gestionar hosts y dispositivos")).toBeTruthy();
    expect(screen.getAllByText("No incluido")).toHaveLength(3);
    expect(screen.getAllByText("Incluido")).toHaveLength(2);
    expect(screen.getByText("relay.test · vía relay")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Vincular este teléfono" })).toBeTruthy();
    expect(
      screen.getByText(
        "Inicia sesión en rein-connect primero y vuelve a escanear el código de vinculación.",
      ),
    ).toBeTruthy();
    expect(screen.queryByText("View threads")).toBeNull();
  });

  it("relabels a pairing error already on screen when the language changes", async () => {
    const expires = Math.floor((Date.now() + 10 * 60_000) / 1_000);
    // Signed out, so the claim stops at once with an error for the page.
    await act(async () => {
      await pairMachine(
        `rein://pair?c=https://relay.test&m=atlas&k=bW9jay1ub2lzZS1rZXktZm9yLWRlbW8tcGFpcmluZyE&p=view&e=${expires}`,
      );
    });
    // The store keeps the kind, not the words of the language that was active.
    expect(remoteStore.getState().error).toEqual({ kind: "signInToScan" });
    render(<PairingPage />);
    expect(
      screen.getByText("Sign in to rein-connect first, then scan the pairing code again."),
    ).toBeTruthy();

    await act(() => setLocalePreference("es"));
    expect(
      screen.getByText(
        "Inicia sesión en rein-connect primero y vuelve a escanear el código de vinculación.",
      ),
    ).toBeTruthy();
    await act(() => setLocalePreference("ja"));
    expect(screen.getByText(i18n.t("shell:pairingErrors.signInToScan"))).toBeTruthy();
    expect(screen.queryByText(/Sign in to rein-connect first/)).toBeNull();
  });

  it("keeps a relay's own error text as sent in every language", async () => {
    remoteStore.setState({ ...initial, error: { kind: "sent", text: "relay said no" } });
    render(<PairingPage />);
    await act(() => setLocalePreference("zh-CN"));
    expect(screen.getByText("relay said no")).toBeTruthy();
  });

  it("asks to compare the code in the active language", async () => {
    sasState(false);
    render(<PairingPage />);
    expect(screen.getByRole("main", { name: "Check the code for atlas" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "They match" })).toBeTruthy();

    await act(() => setLocalePreference("zh-CN"));
    expect(screen.getByRole("main", { name: "核对 atlas 的代码" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "一致" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "不一致" })).toBeTruthy();
    expect(screen.getByTestId("pair-sas").textContent).toBe("1234 5678 9012");
  });

  it("says what matching and different codes mean, plainly, in every language", async () => {
    sasState(false);
    render(<PairingPage />);
    for (const [locale, note] of [
      [
        "system",
        "atlas shows this code under Settings → Devices. If it reads the same, no third party can read this connection. If it is different, someone between you and the host has replaced the key.",
      ],
      [
        "ja",
        "atlas の「設定 → デバイス」にこのコードが表示されます。同じであれば、この接続を第三者が読み取ることはできません。異なる場合は、あなたとホストの間で何者かが鍵を差し替えています。",
      ],
      [
        "zh-CN",
        "atlas 会在“设置 → 设备”下显示此代码。如果两者相同，任何第三方都无法读取此连接。如果不同，说明你和主机之间有人替换了密钥。",
      ],
      [
        "es",
        "atlas muestra este código en Ajustes → Dispositivos. Si coincide, ningún tercero puede leer esta conexión. Si es distinto, alguien entre tú y el host ha cambiado la clave.",
      ],
    ] as const) {
      await act(() => setLocalePreference(locale));
      expect(screen.getByText(note), locale).toBeTruthy();
    }
  });

  it("says a failed pairing could not be completed, in every language", async () => {
    for (const [locale, claimFailed] of [
      ["system", "Could not complete that pairing."],
      ["zh-CN", "无法完成该配对。"],
      ["es", "No se pudo completar la vinculación."],
      ["ja", "ペアリングを完了できませんでした。"],
    ] as const) {
      await act(() => setLocalePreference(locale));
      expect(i18n.t("shell:pairingErrors.claimFailed"), locale).toBe(claimFailed);
    }
    await act(() => setLocalePreference("es"));
    expect(i18n.t("shell:remoteToasts.pairingFailed")).toBe("No se pudo crear la vinculación.");
  });

  it("waits for the host in the active language", async () => {
    await act(() => setLocalePreference("ja"));
    sasState(true);
    render(<PairingPage />);
    expect(screen.getByTestId("pair-waiting").textContent).toBe("atlas を待っています");
    expect(screen.getByRole("button", { name: "ホストを待っています…" })).toBeTruthy();
  });

  it("names the host that has to approve the phone in Spanish", async () => {
    await act(() => setLocalePreference("es"));
    sasState(true);
    render(<PairingPage />);
    expect(
      screen.getByText(
        "En atlas, abre Ajustes → Dispositivos y confirma el mismo código. Esta pantalla se actualiza cuando atlas apruebe este teléfono.",
      ),
    ).toBeTruthy();
  });
});

describe("Pairing page in the hosted web app (ADR-098)", () => {
  afterEach(() => {
    vi.unstubAllEnvs();
  });

  const PHONE = /phone|teléfono|手机|スマートフォン/;
  const SCAN = /Scan|scan|escane|扫描|スキャン/;

  it("waits on the host's approval of this browser, for a link it was given, in every language", async () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    sasState(false);
    render(<PairingPage />);
    expect(
      screen.getByText("Paired through a link. Compare it before you trust the host."),
    ).toBeTruthy();
    cleanup();

    sasState(true);
    render(<PairingPage />);
    expect(
      screen.getByRole("main", { name: "Waiting for atlas to approve this browser" }),
    ).toBeTruthy();
    expect(screen.getByText("atlas must approve this browser before it can connect.")).toBeTruthy();
    expect(
      screen.getByText(
        "On atlas, open Settings → Devices and confirm the same code. This screen updates when atlas approves this browser.",
      ),
    ).toBeTruthy();
    for (const locale of ["en", "es", "zh-CN", "ja"] as const) {
      await act(() => setLocalePreference(locale));
      expect(document.body.textContent, locale).not.toMatch(PHONE);
      expect(document.body.textContent, locale).not.toMatch(SCAN);
    }
  });

  it("offers a code, not a scan, and speaks of this browser, in every language", async () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    // Earlier tests leave a link pending; a link the hosted app can't read
    // drops it, so the page shows its empty view.
    await act(async () => {
      await pairMachine(
        "rein://pair?c=https%3A%2F%2F&m=atlas&k=bW9jay1ub2lzZS1rZXktZm9yLWRlbW8tcGFpcmluZyE&e=1999999999",
      );
    });
    remoteStore.setState(initial);
    render(<PairingPage />);
    expect(screen.getByRole("heading", { name: "Pair with a code" })).toBeTruthy();
    expect(
      screen.getByText(
        "Credentials stay on the host. You can revoke this browser from any other device.",
      ),
    ).toBeTruthy();
    // The host's pairing link is a `rein://` link: opening it hands it to
    // the operating system, so the page sends it to Add a computer instead.
    expect(
      screen.getByText(
        "Open the code on the host from Settings → Devices, then type it here. Or paste its pairing link or code into Add a computer.",
      ),
    ).toBeTruthy();
    for (const locale of ["en", "es", "zh-CN", "ja"] as const) {
      await act(() => setLocalePreference(locale));
      expect(document.body.textContent, locale).not.toMatch(PHONE);
      expect(document.body.textContent, locale).not.toMatch(SCAN);
      expect(document.body.textContent, locale).toContain(i18n.t("pairing:add.title"));
      expect(document.body.textContent, locale).not.toMatch(
        /in this browser|此浏览器中打开|en este navegador|このブラウザーで/,
      );
    }
  });

  it("asks to pair this browser for a link on its own relay", async () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    const expires = Math.floor((Date.now() + 10 * 60_000) / 1_000);
    await act(async () => {
      await pairMachine(
        `rein://pair?c=${window.location.origin}&m=atlas&k=bW9jay1ub2lzZS1rZXktZm9yLWRlbW8tcGFpcmluZyE&p=view&e=${expires}`,
      );
    });
    render(<PairingPage />);
    expect(screen.getByText("This browser can")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Pair this browser" })).toBeTruthy();
    expect(
      screen.getByText(
        "Credentials stay on atlas. You can revoke this browser from any other device.",
      ),
    ).toBeTruthy();
    for (const locale of ["es", "zh-CN", "ja"] as const) {
      await act(() => setLocalePreference(locale));
      expect(document.body.textContent, locale).not.toMatch(PHONE);
    }
  });

  it("leaves the desktop and phone copy as it was", () => {
    sasState(true);
    render(<PairingPage />);
    expect(
      screen.getByRole("main", { name: "Waiting for atlas to approve this phone" }),
    ).toBeTruthy();
    cleanup();
    sasState(false);
    render(<PairingPage />);
    expect(screen.getByText("Scanned code. Compare it before you trust the host.")).toBeTruthy();
  });

  it("enables Open threads when the host is already paired", async () => {
    const expires = Math.floor((Date.now() + 10 * 60_000) / 1_000);
    await act(async () => {
      await pairMachine(
        `rein://pair?c=https%3A%2F%2Frelay.test&m=atlas&k=bW9jay1ub2lzZS1rZXktZm9yLWRlbW8tcGFpcmluZyE&p=view&e=${expires}`,
      );
    });
    remoteStore.setState({
      ...remoteStore.getState(),
      active: {
        connectUrl: "https://relay.test",
        machineId: "atlas",
        machineName: "atlas",
        daemonNoiseKey: "00".repeat(32),
        addresses: [],
        online: true,
        relay: true,
      },
    });
    vi.mocked(navigate).mockClear();
    render(<PairingPage />);
    const button = screen.getByRole("button", { name: "Open threads" });
    expect((button as HTMLButtonElement).disabled).toBe(false);
    fireEvent.click(button);
    expect(navigate).toHaveBeenCalledWith({ kind: "inbox" }, { root: true });
  });
});
