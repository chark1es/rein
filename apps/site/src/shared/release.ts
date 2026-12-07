import { useEffect, useState } from "react";

export const REPO = "https://github.com/chark1es/rein";
export const RELEASES = `${REPO}/releases/latest`;
/** The hosted web app the relay serves beside this site (ADR-098). */
export const WEB_APP = "/app/";

export type AssetId =
  | "mac-arm"
  | "mac-intel"
  | "win-exe"
  | "win-msi"
  | "linux-appimage"
  | "linux-deb"
  | "android";

export type Platform = "mac" | "windows" | "linux" | "android" | "ios" | "other";

/** File names follow docs/release.md; the version is part of each name. */
const ASSETS: Record<AssetId, { file: (v: string) => string; match: RegExp }> = {
  "mac-arm": { file: (v) => `rein_${v}_aarch64.dmg`, match: /_aarch64\.dmg$/ },
  "mac-intel": { file: (v) => `rein_${v}_x64.dmg`, match: /_x64\.dmg$/ },
  "win-exe": { file: (v) => `rein_${v}_x64-setup.exe`, match: /_x64-setup\.exe$/ },
  "win-msi": { file: (v) => `rein_${v}_x64_en-US.msi`, match: /\.msi$/ },
  "linux-appimage": { file: (v) => `rein_${v}_amd64.AppImage`, match: /\.AppImage$/ },
  "linux-deb": { file: (v) => `rein_${v}_amd64.deb`, match: /\.deb$/ },
  android: { file: () => "app-release.apk", match: /\.apk$/ },
};

export type Release = {
  version: string;
  url: (id: AssetId) => string;
};

function fallback(version: string): Release {
  return {
    version,
    url: (id) => `${REPO}/releases/download/v${version}/${ASSETS[id].file(version)}`,
  };
}

type GitHubRelease = {
  tag_name: string;
  assets: Array<{ name: string; browser_download_url: string }>;
};

let pending: Promise<Release> | null = null;

/**
 * Resolves the latest release's download links from GitHub, falling back to
 * the version this site was built with. Either way every link is a real file.
 */
function loadRelease(): Promise<Release> {
  pending ??= fetch("https://api.github.com/repos/chark1es/rein/releases/latest", {
    headers: { Accept: "application/vnd.github+json" },
  })
    .then((response) => {
      if (!response.ok) throw new Error(String(response.status));
      return response.json() as Promise<GitHubRelease>;
    })
    .then((data) => {
      const version = data.tag_name.replace(/^v/, "");
      const base = fallback(version);
      return {
        version,
        url: (id: AssetId) =>
          data.assets.find((asset) => ASSETS[id].match.test(asset.name))?.browser_download_url ??
          base.url(id),
      };
    })
    .catch(() => fallback(__REIN_VERSION__));
  return pending;
}

export function useRelease(): Release {
  const [release, setRelease] = useState<Release>(() => fallback(__REIN_VERSION__));
  useEffect(() => {
    let live = true;
    void loadRelease().then((next) => live && setRelease(next));
    return () => {
      live = false;
    };
  }, []);
  return release;
}

export function detectPlatform(): Platform {
  if (typeof navigator === "undefined") return "other";
  const ua = navigator.userAgent;
  if (/Android/i.test(ua)) return "android";
  if (/iPhone|iPad|iPod/i.test(ua)) return "ios";
  if (/Mac/i.test(ua)) return navigator.maxTouchPoints > 1 ? "ios" : "mac";
  if (/Win/i.test(ua)) return "windows";
  if (/Linux|X11/i.test(ua)) return "linux";
  return "other";
}

export type PrimaryDownload = { label: string; asset: AssetId | null };

/** The one download the hero offers this visitor. */
export function primaryDownload(platform: Platform): PrimaryDownload {
  switch (platform) {
    case "mac":
      return { label: "Download for macOS", asset: "mac-arm" };
    case "windows":
      return { label: "Download for Windows", asset: "win-exe" };
    case "linux":
      return { label: "Download for Linux", asset: "linux-appimage" };
    case "android":
      return { label: "Download for Android", asset: "android" };
    default:
      return { label: "Download rein", asset: null };
  }
}
