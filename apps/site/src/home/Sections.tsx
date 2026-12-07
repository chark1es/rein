import { Blobatar } from "@blobatar/react";
import {
  AppWindow,
  ArrowUpRight,
  Check,
  Copy,
  KeyRound,
  Laptop,
  QrCode,
  Server,
  ShieldCheck,
  Smartphone,
} from "lucide-react";
import { useEffect, useState } from "react";

import {
  type AssetId,
  detectPlatform,
  type Platform,
  RELEASES,
  REPO,
  type Release,
  WEB_APP,
} from "../shared/release";
import type { Theme } from "../shared/theme";
import { SegButton } from "./Hero";

/* ------------------------------------------------------------------ phone */

export function Phone({ theme, release }: { theme: Theme; release: Release }) {
  const shots = [
    {
      id: "phone-inbox",
      alt: "The phone inbox: threads across hosts with their state, and the tab bar.",
    },
    {
      id: "phone-approval",
      alt: "An approval sheet on the phone: the exact command, the folder, and Deny or Approve.",
    },
    { id: "phone-thread", alt: "A thread on the phone with its host, harness and pull request." },
  ];
  return (
    <section className="s-section s-section-tint" id="phone" aria-labelledby="phone-title">
      <div className="s-wrap s-phone">
        <div className="s-phone-copy">
          <h2 id="phone-title">Answer from your phone.</h2>
          <p>
            Away from the desk, the question is short: is anything stuck, did it finish, does it
            need me. The phone app answers it in thumb reach. Approve from a sheet that shows the
            exact command, reply, snooze, or settle, then put the phone away.
          </p>
          <ul className="s-checks">
            <li>
              <Check size={14} strokeWidth={2} aria-hidden="true" />
              Alerts when a thread needs you or finishes, off until you turn them on.
            </li>
            <li>
              <Check size={14} strokeWidth={2} aria-hidden="true" />
              Pair with a QR code from the desktop app. Revoke a lost phone from anywhere.
            </li>
            <li>
              <Check size={14} strokeWidth={2} aria-hidden="true" />
              The same threads, terminal, changes and pull requests as the desktop.
            </li>
          </ul>
          <div className="s-actions">
            <a className="s-btn s-btn-quiet" href={release.url("android")}>
              <Smartphone size={14} strokeWidth={1.75} aria-hidden="true" />
              Android app (.apk)
            </a>
          </div>
        </div>
        <div className="s-phones">
          {shots.map((shot) => (
            <figure key={shot.id} className="s-phone-frame">
              <img
                src={`/shots/${shot.id}-${theme}.webp`}
                alt={shot.alt}
                width={780}
                height={1688}
                loading="lazy"
              />
            </figure>
          ))}
        </div>
      </div>
    </section>
  );
}

/* ----------------------------------------------------------------- routes */

type Route = "direct" | "tailscale" | "relay";

const ROUTES: Record<Route, { name: string; text: string }> = {
  direct: {
    name: "Direct",
    text: "On the same network, a client talks straight to the daemon's LAN address. Fastest, and nothing else is involved.",
  },
  tailscale: {
    name: "Tailscale",
    text: "Anywhere on your tailnet. The daemon finds Tailscale on its own and advertises its tailnet address.",
  },
  relay: {
    name: "Relay",
    text: "Anywhere else, through rein-connect. The relay forwards encrypted frames it cannot read, and you can host your own.",
  },
};

const PATHS: Record<Route, string> = {
  direct: "M0 120 L760 120",
  tailscale: "M0 120 C 200 22, 560 22, 760 120",
  relay: "M0 120 C 140 120, 220 206, 380 206 C 540 206, 620 120, 760 120",
};

export function Routes() {
  const [route, setRoute] = useState<Route>("relay");
  return (
    <section className="s-section" aria-labelledby="routes-title">
      <div className="s-wrap">
        <div className="s-section-head">
          <h2 id="routes-title">Your machines, from anywhere. Nothing readable in between.</h2>
          <p>
            Agents run on machines you own. Your desktop, phone and browser reach them over the best
            path available, and every path carries the same end-to-end encrypted session.
          </p>
        </div>

        <div className="s-routes">
          <div className="s-routes-bar">
            <div className="s-seg" role="radiogroup" aria-label="Connection path">
              {(Object.keys(ROUTES) as Route[]).map((key) => (
                <SegButton key={key} active={route === key} onClick={() => setRoute(key)}>
                  {ROUTES[key].name}
                </SegButton>
              ))}
            </div>
            <p aria-live="polite">{ROUTES[route].text}</p>
          </div>

          <div className="s-routes-map">
            <ul className="s-routes-ends" aria-label="Your devices">
              <li>
                <Laptop size={16} strokeWidth={1.75} aria-hidden="true" />
                Desktop
              </li>
              <li>
                <Smartphone size={16} strokeWidth={1.75} aria-hidden="true" />
                Phone
              </li>
              <li>
                <AppWindow size={16} strokeWidth={1.75} aria-hidden="true" />
                Browser
              </li>
            </ul>
            <svg
              className="s-routes-svg"
              viewBox="0 0 760 240"
              role="img"
              aria-label={`${ROUTES[route].name} path from your devices to your machines`}
            >
              {(Object.keys(PATHS) as Route[]).map((key) => (
                <path
                  key={key}
                  d={PATHS[key]}
                  className="s-route"
                  data-on={route === key || undefined}
                />
              ))}
              <path d={PATHS[route]} className="s-route-flow" key={`flow-${route}`} />
              <g className="s-route-relay" data-on={route === "relay" || undefined}>
                <rect x="316" y="190" width="128" height="32" rx="8" />
                <text x="380" y="210" textAnchor="middle">
                  rein-connect
                </text>
              </g>
              <text
                className="s-route-label"
                data-on={route === "direct" || undefined}
                x="380"
                y="108"
                textAnchor="middle"
              >
                LAN
              </text>
              <text
                className="s-route-label"
                data-on={route === "tailscale" || undefined}
                x="380"
                y="40"
                textAnchor="middle"
              >
                tailnet
              </text>
            </svg>
            <ul className="s-routes-ends s-routes-hosts" aria-label="Your machines">
              {[
                ["atlas", "macOS"],
                ["orion", "Linux"],
                ["atlas-wsl", "WSL"],
              ].map(([host, os]) => (
                <li key={host}>
                  <Blobatar
                    name={`machine:${host}`}
                    size={18}
                    background={false}
                    aria-hidden="true"
                  />
                  <span>
                    {host} <span className="s-muted">{os}</span>
                  </span>
                </li>
              ))}
            </ul>
          </div>

          <ul className="s-facts">
            <li>
              <ShieldCheck size={16} strokeWidth={1.75} aria-hidden="true" />
              <div>
                <h3>Encrypted end to end</h3>
                <p>
                  Each client runs a Noise session with the daemon, keyed at pairing. The relay
                  forwards it without reading it: prompts, code and terminal output stay inside.
                </p>
              </div>
            </li>
            <li>
              <QrCode size={16} strokeWidth={1.75} aria-hidden="true" />
              <div>
                <h3>Paired, not shared</h3>
                <p>
                  A device joins by scanning a QR code with the scopes you pick. Any device can be
                  revoked, and the list shows when each one was last seen.
                </p>
              </div>
            </li>
            <li>
              <KeyRound size={16} strokeWidth={1.75} aria-hidden="true" />
              <div>
                <h3>Secrets stay on the host</h3>
                <p>
                  API keys, harness logins and MCP credentials live on the machine that uses them.
                  Other devices see that a credential exists, never its value.
                </p>
              </div>
            </li>
          </ul>
          <p className="s-fine">
            If you turn on phone alerts, a thread's title and project name travel through the relay
            to Apple or Google so the notification can say which thread needs you.{" "}
            <a href="/privacy/#what-we-collect-and-why">What the hosted relay keeps</a>
          </p>
        </div>
      </div>
    </section>
  );
}

/* -------------------------------------------------------------- harnesses */

const SUBS = [
  {
    name: "Claude Code",
    seed: "harness:atlas:claude_code",
    uses: "Your Claude plan or Anthropic API key",
  },
  { name: "Codex", seed: "harness:atlas:codex", uses: "Your ChatGPT plan or OpenAI API key" },
  { name: "OpenCode", seed: "harness:atlas:opencode", uses: "Any provider OpenCode is set up for" },
  { name: "Antigravity", seed: "harness:atlas:antigravity", uses: "Your Google account" },
  {
    name: "ACP agents",
    seed: "harness:atlas:acp",
    uses: "Any local command that speaks the Agent Client Protocol",
  },
];

export function Harnesses() {
  return (
    <section className="s-section" aria-labelledby="subs-title">
      <div className="s-wrap s-split">
        <div className="s-split-copy">
          <h2 id="subs-title">Bring the subscriptions you already pay for.</h2>
          <p>
            rein drives the agent CLIs installed on each host, signed in the way they already are.
            It doesn't resell tokens, and your keys never leave the host they're on.
          </p>
          <p>
            Several accounts? Put CLIProxyAPI in front and rein can fail a limited turn over to
            another account or harness, or resume it when the limit resets.
          </p>
        </div>
        <ul className="s-subs" aria-label="Supported harnesses">
          {SUBS.map((sub) => (
            <li key={sub.name}>
              <Blobatar name={sub.seed} size={20} background={false} aria-hidden="true" />
              <span className="s-subs-name">{sub.name}</span>
              <span className="s-subs-uses">{sub.uses}</span>
            </li>
          ))}
        </ul>
      </div>
    </section>
  );
}

/* -------------------------------------------------------------- self-host */

const COMPOSE = `cp deploy/.env.example deploy/.env
# Fill REIN_PG_PASSWORD, REIN_CONNECT_KEK and REIN_CONNECT_SIGNING_KEY
docker compose -f deploy/docker-compose.yml up -d --wait
curl -fsS http://localhost:8787/healthz`;

function CopyButton({ text, label }: { text: string; label: string }) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const t = window.setTimeout(() => setCopied(false), 1600);
    return () => window.clearTimeout(t);
  }, [copied]);
  return (
    <button
      type="button"
      className="s-iconbtn"
      aria-label={copied ? "Copied" : label}
      title={copied ? "Copied" : label}
      onClick={() => {
        void navigator.clipboard?.writeText(text).then(
          () => setCopied(true),
          () => undefined,
        );
      }}
    >
      {copied ? (
        <Check size={14} strokeWidth={2} aria-hidden="true" />
      ) : (
        <Copy size={14} strokeWidth={1.75} aria-hidden="true" />
      )}
    </button>
  );
}

export function SelfHost() {
  return (
    <section className="s-section s-section-tint" id="self-host" aria-labelledby="host-title">
      <div className="s-wrap s-split">
        <div className="s-split-copy">
          <h2 id="host-title">Run your own relay, or none at all.</h2>
          <p>
            The hosted relay at <code>rein.spwnd.dev</code> is there so the apps work out of the
            box. You never need it on a LAN or a tailnet, and rein-connect is the same image we run:
            Postgres, one container, any OIDC provider.
          </p>
          <p>
            The daemon, the relay and the apps are MIT licensed. Read the code, change the UI, add a
            harness, ship your own build.
          </p>
          <div className="s-actions">
            <a className="s-btn s-btn-quiet" href={`${REPO}/blob/main/docs/self-hosting.md`}>
              <Server size={14} strokeWidth={1.75} aria-hidden="true" />
              Self-hosting guide
            </a>
            <a className="s-btn s-btn-ghost" href={REPO}>
              Browse the source
              <ArrowUpRight size={12} strokeWidth={2} aria-hidden="true" />
            </a>
          </div>
        </div>
        <div className="s-code">
          <div className="s-code-head">
            <span>deploy rein-connect</span>
            <CopyButton text={COMPOSE} label="Copy commands" />
          </div>
          <pre>
            <code>
              {COMPOSE.split("\n").map((line) => (
                <span key={line} className={line.startsWith("#") ? "s-code-cm" : undefined}>
                  {line.startsWith("#") ? (
                    line
                  ) : (
                    <>
                      <span className="s-code-ps" aria-hidden="true">
                        ${" "}
                      </span>
                      {line}
                    </>
                  )}
                  {"\n"}
                </span>
              ))}
            </code>
          </pre>
        </div>
      </div>
    </section>
  );
}

/* -------------------------------------------------------------- downloads */

type Row = {
  platform: Platform;
  name: string;
  note: string;
  files: Array<{ id: AssetId; label: string }>;
};

const ROWS: Row[] = [
  {
    platform: "mac",
    name: "macOS",
    note: "Signed and notarised.",
    files: [
      { id: "mac-arm", label: "Apple silicon" },
      { id: "mac-intel", label: "Intel" },
    ],
  },
  {
    platform: "windows",
    name: "Windows",
    note: "WSL distros show up as their own hosts.",
    files: [
      { id: "win-exe", label: "Installer (.exe)" },
      { id: "win-msi", label: ".msi" },
    ],
  },
  {
    platform: "linux",
    name: "Linux",
    note: "x86_64 desktop builds.",
    files: [
      { id: "linux-appimage", label: "AppImage" },
      { id: "linux-deb", label: ".deb" },
    ],
  },
  {
    platform: "android",
    name: "Android",
    note: "Pairs with a desktop or a headless host.",
    files: [{ id: "android", label: "APK" }],
  },
];

export function Downloads({ release }: { release: Release }) {
  const [platform, setPlatform] = useState<Platform>("other");
  useEffect(() => setPlatform(detectPlatform()), []);
  return (
    <section className="s-section s-close" id="download" aria-labelledby="download-title">
      <div className="s-wrap">
        <div className="s-section-head">
          <h2 id="download-title">Leave the desk. Nothing gets stuck.</h2>
          <p>
            Install the desktop app on any machine that should run agents; it brings its own daemon.
            Then pair your phone.
          </p>
        </div>
        <ul className="s-downloads" aria-label={`Downloads for rein ${release.version}`}>
          {ROWS.map((row) => (
            <li key={row.platform} data-current={row.platform === platform || undefined}>
              <div className="s-dl-name">
                <span>{row.name}</span>
                {row.platform === platform && <span className="s-dl-you">This device</span>}
              </div>
              <span className="s-dl-note">{row.note}</span>
              <span className="s-dl-files">
                {row.files.map((file, i) => (
                  <a
                    key={file.id}
                    className={
                      row.platform === platform && i === 0
                        ? "s-btn s-btn-primary s-btn-sm"
                        : "s-btn s-btn-quiet s-btn-sm"
                    }
                    href={release.url(file.id)}
                  >
                    {file.label}
                  </a>
                ))}
              </span>
            </li>
          ))}
          <li>
            <div className="s-dl-name">
              <span>Browser</span>
            </div>
            <span className="s-dl-note">
              Sign in and use the computers on your account from any browser. Nothing to install.
            </span>
            <span className="s-dl-files">
              <a className="s-btn s-btn-quiet s-btn-sm" href={WEB_APP}>
                Open in browser
              </a>
            </span>
          </li>
          <li>
            <div className="s-dl-name">
              <span>Headless</span>
            </div>
            <span className="s-dl-note">
              The <code>reind</code> daemon alone, for servers and VPSs. Linux, macOS and Windows.
            </span>
            <span className="s-dl-files">
              <a className="s-btn s-btn-quiet s-btn-sm" href={RELEASES}>
                All files
              </a>
            </span>
          </li>
        </ul>
        <p className="s-dl-foot">
          <span className="num">rein {release.version}</span>
          <span aria-hidden="true">·</span>
          <a href={`${REPO}/blob/main/CHANGELOG.md`}>Changelog</a>
          <span aria-hidden="true">·</span>
          <a href={RELEASES}>Checksums and signatures</a>
        </p>
      </div>
    </section>
  );
}
