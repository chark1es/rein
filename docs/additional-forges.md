# Additional forges

Bitbucket Data Center, GitCafe, Cursor Origin and TanStack Source. They use the
same pull request surface as the forges in [forges.md](forges.md); this page
covers how each one connects and what rein does not do there.

| Forge | Where | Connect with | Client |
| --- | --- | --- | --- |
| Bitbucket Data Center | your company's own server | HTTP access token | `bitbucket_data_center.rs` |
| GitCafe | `git.cafe`, `staging.git.cafe` | personal access token, or the `cafe` CLI's login | `gitcafe.rs` |
| Cursor Origin | `origin.cursor.com` | the `origin` CLI's login | `cursor_origin.rs` |
| TanStack Source (private beta, off by default) | `source.tanstack.com` | personal access token, or the `src` CLI's login | `tanstack_source.rs` |

## What works

| | Data Center | GitCafe | Cursor Origin | TanStack Source |
| --- | --- | --- | --- | --- |
| List open, mine, review requested, by branch | yes | yes | yes [1] | yes |
| Detail, commits, diff | yes | yes | yes | yes |
| Comments, line threads, reviews | yes | yes | yes | yes |
| Checks | yes | yes | yes | yes |
| Required checks marked | no | yes | no | yes |
| Comment, reply | yes | yes | yes | yes |
| Open a pull request, also as a draft | yes [2] | yes [3] | yes | yes |

1. **Review requested** uses Origin's search, which Origin calls a preview.
   Where it is not enabled, the list shows Origin's refusal.
2. Drafts need Bitbucket 8.18. An older server would ignore the flag and open
   the request ready for review, so rein checks the version and refuses first.
3. GitCafe opens a request ready for review, and rein makes it a draft right
   after. If that step fails, rein checks GitCafe once more. If it cannot
   confirm draft status, rein shows the created request and warns that it
   may be ready for review. Open that request to check before taking further action.

**Not on any of the four:** merge, close, edit, submit a review, resolve a
thread, change reviewers or labels, re-run checks, CI logs and artifacts,
stacks, issues, and a pull request from a fork. Most of these exist on the forge
and only lack a client here, so the capability flags are `false` and the UI and
the agent tools do not offer them. Bitbucket Data Center and Cursor Origin have
no issue tracker of their own.

## Bitbucket Data Center

A separate forge from Bitbucket Cloud (`bitbucket_data_center` next to
`bitbucket`). The API, the tokens and the addresses differ, and an account of
one never serves the other. Each form refuses the other's address.

- **Base URL:** the address you open Bitbucket at, with any path it is mounted
  below (`https://example.com/bitbucket`). `http` is accepted, as for the other
  self-hosted forges; the token then travels unencrypted.
- **Token:** an HTTP access token from **Manage account → HTTP access tokens**
  with *Repository write* (*read* is enough to look). It is sent as Bearer. rein
  acts as the account the token belongs to, which the server names in the
  `X-AUSERNAME` header; a server that does not is refused when it is added.
- **Remotes:** a server is never guessed from its name. Adding an account makes
  its web host known, and the server's own clone links name its SSH host, which
  is kept in `forge-ssh-hosts.json` in the data directory. Recognised forms are
  `<server>/scm/<project>/<repo>.git` and, over SSH, `<project>/<repo>.git`.
  An SSH alias, or a server that lists no repository to the account, goes in
  `forge-hosts.json`:

  ```json
  {
    "hosts": [
      {
        "host": "ssh.example.com",
        "forge": "bitbucket_data_center",
        "base_url": "https://example.com/bitbucket"
      }
    ]
  }
  ```

  A host names one forge. Two servers on one host name, on different ports, need
  different SSH hosts to be told apart, and only the first is recognised by its
  web host.
- **Owner:** the project key in upper case, or `~user` for a personal project.
- Tasks are comments that block the merge. An inline task is a thread, resolved
  when the task is. A general comment's resolved state is not shown.
- A build has no start or end time: the API only reports when it was recorded.
- Bitbucket's web form adds a repository's default reviewers. The API does not,
  so a request opened from rein has none.
- The builds are read from `/rest/build-status/latest`, which lists every build
  of a commit. Atlassian documents it as deprecated; its replacement needs each
  build's key.

## GitCafe

Choose `https://git.cafe` or `https://staging.git.cafe` on the computer that
will use the account. The token form and **Import from cafe** share that choice.
Confirm the host in the import dialog before continuing.

- **Token:** a personal access token (`gct_…`) from **Settings → Tokens**. The
  **Agent / CLI** template covers everything rein does.
- **From the CLI:** **Import from cafe** reads the login `cafe auth login`
  stored. `cafe` has no command that prints a token, so rein asks the Git
  credential helper that `cafe auth http setup` installs. That helper is not in
  GitCafe's CLI reference, so a later version may change it; a pasted token does
  not depend on it.
- A token without `pr:review:read` still reads everything else; the reviews are
  empty.
- Someone synced from GitHub goes by their GitCafe handle when they linked one.
- GitCafe says that a line is gone from the diff only for comments that came
  from GitHub. Other threads are never marked outdated.
- Files GitCafe finds too large to send are listed without their lines.

## Cursor Origin

Install the [Origin CLI](https://cursor.com/docs/origin/cli) on the computer the
daemon runs on, run `origin auth login`, then choose **Connect Origin CLI** in
Settings → Forges.

**rein stores no Origin credential, and there is no token field.** A browser
login is bound to a key the CLI keeps (DPoP): every request carries a fresh proof
signed with it, and the token alone is refused. A Cursor API key is not accepted
as a token either. Origin's documentation names `origin api` for requests made as
a user, so that is what the client runs:

- One request is one `origin api` process, four at a time, stopped after 30
  seconds. It is slower than the other forges.
- A comment or description goes through standard input. It never appears in the
  process list.
- The account records the email used to connect. Reads can reuse a successful
  identity check for five minutes. Each write runs `origin auth status` again
  immediately before `origin api`. A changed login, failed check or explicitly
  invalid token stops the write. The two commands are separate processes, so
  avoid switching accounts during a write.
- One Origin account per computer. Removing it leaves the CLI signed in.
- `CURSOR_AUTH_TOKEN` and `CURSOR_API_KEY` in the daemon's environment take
  precedence over the stored login, as they do for the CLI itself.

The API is in early beta. Other limits:

- Origin keeps a line comment on the version it was left on, so a thread is
  marked outdated as soon as the head moves.
- Origin does not say which files are binary. They are listed without lines.
- Pull requests of a repository mirrored from GitHub stay on GitHub.

Remotes are `https://origin.cursor.com/<owner>/<repo>.git`; pages are at
`https://cursor.com/codebase/<owner>/<repo>`.

## TanStack Source

TanStack Source is an invite-only private beta. It is **off** unless the daemon
starts with:

```sh
export REIN_TANSTACK_SOURCE=1
```

`1` and `true` turn it on. Off, the daemon does not list it, so Settings does not
offer it; it does not recognise its remotes; and it refuses to add, import or use
an account. An account added while it was on stays in the list so that it can be
removed. A client reads the daemon's list and has no switch of its own.

- **Token:** a personal access token (`tsp_…`) from
  `source.tanstack.com/settings/tokens` with read and write access to
  repositories and pull requests. Your account needs access to the beta.
- **From the CLI:** **Import from src** reads `src auth token --hostname
  source.tanstack.com`.
- A list row names no base branch, so rein reads each request it shows: 26
  requests for a page of 25.
- Source reports no time of the last change. **Updated** is the merge time, or
  the creation time.
- A pull request that is private on a public repository is read like any other.
  rein does not open one, and maps the companion `<repo>.private` to its
  repository.

## Importing from a CLI

`cafe` and `src` follow the rules of [`gh` and `glab`](forges.md#importing-from-gh-or-glab):
nothing is read before you confirm, the host is always named, nothing a CLI
printed reaches an error, and a token the forge rejects is read again from the
CLI at most once a minute, for the same user only. `CAFE_HOST`, `CAFE_TOKEN`,
`SRC_HOST` and `SRC_TOKEN` are hidden from them, so the stored login answers and
not a token meant for another host.

## Adding another forge

A forge's kind and credential source are in `rein-protocol::forge`. A new kind
also needs a client in `client_for_with_budget`, a row in `capabilities` and
`capability_entries`, its hosts and address rules in `remote.rs`, and in the UI
an entry in `store.ts` (label, links) and `ForgeSettings.tsx`. `paging.rs` reads
lists that link their next page with a cursor.

An older client does not know a new kind. Clients offer only the forges a daemon
lists, so the reverse, an older daemon, is safe.

## Testing

```sh
cargo test -p rein-forge --test additional_forges
cargo test -p rein-daemon forge::
```

The three HTTP clients run against a local wiremock server and Cursor Origin
against a script that stands in for its CLI. The recorded answers are written
from the providers' API descriptions; there is no live test for these four.
