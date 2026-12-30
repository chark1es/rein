/**
 * rein-connect credentials in the platform secret store.
 *
 * This is a thin, feature-specific view over `lib/platform/secrets.ts`: the
 * one store every credential goes through (ADR-038). Session and refresh tokens
 * must never sit in `localStorage` or `sessionStorage`; on the desktop they go
 * to the OS keychain, on mobile to the Keystore/Keychain, and on the web to
 * AES-GCM envelopes in IndexedDB.
 */

import {
  deleteSecret as deletePlatformSecret,
  getSecret as getPlatformSecret,
  getSecretStrict as getPlatformSecretStrict,
  letGoOfSecret as letGoOfPlatformSecret,
  peekSecret as peekPlatformSecret,
  readSecretFresh as readPlatformSecretFresh,
  setSecret as setPlatformSecret,
} from "@/lib/platform/secrets";

const PREFIX = "rein.remote.";

/** Reads one connect secret, or `null` when it was never stored. */
export function getSecret(key: string): Promise<string | null> {
  return getPlatformSecret(PREFIX + key);
}

/**
 * Reads one connect secret, throwing when the store could not answer rather
 * than reporting it missing (`getSecretStrict`).
 */
export function getSecretStrict(key: string): Promise<string | null> {
  return getPlatformSecretStrict(PREFIX + key);
}

/** One connect secret as this page has it (`peekSecret`). */
export function peekSecret(key: string): string | null {
  return peekPlatformSecret(PREFIX + key);
}

/** Reads one connect secret past this page's cache (`readSecretFresh`). */
export function readSecretFresh(key: string): Promise<string | null> {
  return readPlatformSecretFresh(PREFIX + key);
}

/** The platform store's name for the saved rein-connect session. */
export const CREDENTIALS_SECRET = `${PREFIX}credentials`;

/** Stores one connect secret. */
export function setSecret(key: string, value: string): Promise<void> {
  return setPlatformSecret(PREFIX + key, value);
}

/** Drops this page's copy of one connect secret, and leaves the stored one. */
export function letGoOfSecret(key: string): void {
  letGoOfPlatformSecret(PREFIX + key);
}

/** Removes one connect secret; a missing entry is not an error. */
export function deleteSecret(key: string): Promise<void> {
  return deletePlatformSecret(PREFIX + key);
}
