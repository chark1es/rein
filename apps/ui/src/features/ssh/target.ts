/**
 * The one destination the shell takes (`user@host`, a host, or an SSH alias,
 * with an optional `:port`), from the two fields the page shows.
 */

/** A user name typed with the server wins over the Username field. */
export function composeTarget(server: string, username: string): string {
  const host = server.trim();
  const user = username.trim();
  return host === "" || user === "" || host.includes("@") ? host : `${user}@${host}`;
}

/** Splits a `user@host` typed or pasted as the server, or null when it is not one. */
export function splitServer(value: string): { username: string; server: string } | null {
  const match = /^([^\s@]+)@([^\s@]+)$/.exec(value.trim());
  return match ? { username: match[1] as string, server: match[2] as string } : null;
}

/**
 * The command that puts the person's public key on `target`. Anything but a
 * plain user, host and port gets the generic form: it is meant to be pasted
 * into a shell. Not translated.
 */
export function copyKeyCommand(target: string): string {
  const match = /^((?:\w[\w.+-]*@)?\w[\w.-]*)(?::(\d{1,5}))?$/.exec(target);
  if (!match) return "ssh-copy-id user@host";
  return match[2] ? `ssh-copy-id -p ${match[2]} ${match[1]}` : `ssh-copy-id ${match[1]}`;
}
