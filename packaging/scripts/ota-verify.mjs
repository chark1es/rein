#!/usr/bin/env node
// Verifies a minisign signature the way the phone does (ADR-120), so a publish
// fails before upload when TAURI_SIGNING_PRIVATE_KEY does not belong to the
// public key the phones were built with.
//
//   node packaging/scripts/ota-verify.mjs <file> <file.sig> <public key>
//
// The public key is given like REIN_UPDATER_PUBKEY: a `.key.pub` text, the
// base64 of that text (Tauri's form), or the bare base64 key. The signature is
// `.minisig` text or its base64 (what `tauri signer sign` writes). Accepts the
// prehashed (`ED`) and legacy (`Ed`) forms, and always checks the key id and
// the global signature over the trusted comment, as minisign-verify does.
// Node's crypto only; no packages.

import { createHash, createPublicKey, verify } from "node:crypto";
import { readFileSync } from "node:fs";

/** DER prefix of an Ed25519 SubjectPublicKeyInfo; the 32 key bytes follow. */
const ED25519_SPKI = Buffer.from("302a300506032b6570032100", "hex");

function fail(message) {
  console.error(`ota-verify: ${message}`);
  process.exit(1);
}

function compact(text) {
  return text.replace(/\s+/g, "");
}

function decodeBase64(text) {
  const clean = compact(text);
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(clean)) return null;
  return Buffer.from(clean, "base64");
}

/** The minisign text, from either the text itself or its base64. */
function minisignText(raw) {
  const text = raw.replace(/\r\n/g, "\n").trim();
  if (text.startsWith("untrusted comment:")) return text;
  const decoded = decodeBase64(text);
  const inner = decoded?.toString("utf8");
  return inner?.includes("untrusted comment:") ? inner.trim() : null;
}

function parsePublicKey(raw) {
  const text = minisignText(raw);
  const blob = decodeBase64(text ? (text.split("\n")[1] ?? "") : raw);
  if (!blob || blob.length !== 42 || blob.subarray(0, 2).toString() !== "Ed") {
    fail("the public key is not a minisign Ed25519 key");
  }
  return {
    keyId: blob.subarray(2, 10),
    key: createPublicKey({
      key: Buffer.concat([ED25519_SPKI, blob.subarray(10)]),
      format: "der",
      type: "spki",
    }),
  };
}

function parseSignature(raw) {
  const text = minisignText(raw);
  if (!text) fail("the signature is not minisign text or its base64");
  const lines = text.split("\n");
  const blob = decodeBase64(lines[1] ?? "");
  const trusted = lines[2] ?? "";
  const global = decodeBase64(lines[3] ?? "");
  if (!blob || blob.length !== 74) fail("the signature line is malformed");
  if (!trusted.startsWith("trusted comment: ")) fail("the trusted comment is missing");
  if (!global || global.length !== 64) fail("the global signature is malformed");
  const algorithm = blob.subarray(0, 2).toString();
  if (algorithm !== "ED" && algorithm !== "Ed") fail(`unknown signature algorithm ${algorithm}`);
  return {
    prehashed: algorithm === "ED",
    keyId: blob.subarray(2, 10),
    signature: blob.subarray(10),
    trusted: Buffer.from(trusted.slice("trusted comment: ".length), "utf8"),
    global,
  };
}

function main() {
  const [file, sigFile, publicKey] = process.argv.slice(2);
  if (!file || !sigFile || !publicKey) {
    console.error("usage: ota-verify.mjs <file> <file.sig> <public key>");
    process.exit(2);
  }
  const data = readFileSync(file);
  const pk = parsePublicKey(publicKey);
  const sig = parseSignature(readFileSync(sigFile, "utf8"));
  if (!sig.keyId.equals(pk.keyId)) {
    fail("the signature was made with another key than the public key given");
  }
  const message = sig.prehashed ? createHash("blake2b512").update(data).digest() : data;
  if (!verify(null, message, pk.key, sig.signature)) fail("the signature does not match");
  if (!verify(null, Buffer.concat([sig.signature, sig.trusted]), pk.key, sig.global)) {
    fail("the trusted comment's signature does not match");
  }
}

main();
