import type { ForgeRepoRef } from "@/gen";

/** Names one pull request in this device's storage, on every computer alike. */
export function prKey(repo: ForgeRepoRef, number: number): string {
  const base = repo.base_url.replace(/\/+$/, "").toLowerCase();
  return `${repo.forge}:${base}/${repo.owner}/${repo.repo}#${number}`;
}
