import { blake3Hex } from "@/features/attachments/blake3";
import type { ForgeFileDiff, ForgePrSummary, ForgeRepoRef } from "@/gen";

/** Names one pull request in this device's storage, on every computer alike. */
export function prKey(repo: ForgeRepoRef, number: number): string {
  const base = repo.base_url.replace(/\/+$/, "").toLowerCase();
  return `${repo.forge}:${base}/${repo.owner}/${repo.repo}#${number}`;
}

/**
 * What a file with no complete patch is remembered against. A forge that does
 * not report the head commit leaves only the update time, which also moves
 * for a comment: the file then asks to be looked at again once too often,
 * never once too few.
 */
export function prRevision(summary: ForgePrSummary): string {
  return summary.head_sha ?? summary.updated_at;
}

const known = new WeakMap<ForgeFileDiff, { revision: string; print: string }>();

/**
 * A short digest of what a file's diff shows.
 *
 * A push that leaves the diff alone keeps the digest, so the file stays
 * reviewed. A binary, omitted or shortened patch can hide a change, so its
 * digest also holds the revision and any push renews it.
 */
export function fileFingerprint(file: ForgeFileDiff, revision: string): string {
  const cached = known.get(file);
  if (cached?.revision === revision) return cached.print;
  const partial = file.binary || file.truncated || file.patch === null;
  const text = JSON.stringify([
    file.path,
    file.previous_path,
    file.status,
    file.additions,
    file.deletions,
    file.patch,
    partial ? revision : null,
  ]);
  const print = blake3Hex(new TextEncoder().encode(text)).slice(0, 16);
  known.set(file, { revision, print });
  return print;
}
