# Forges

`rein-forge` is the provider-agnostic pull-request layer behind the PR view. It
talks to GitHub, GitLab, Gitea, Forgejo, Bitbucket Cloud and Azure DevOps
Services, normalises their answers into the types in `rein-protocol::forge`, and
keeps credentials and writes inside the daemon. The UI never sees a token and
never speaks a forge API directly.

Bitbucket Data Center, GitCafe, Cursor Origin and TanStack Source are described
in [additional-forges.md](additional-forges.md).

## Supported forges

| Forge | Public host | Self-hosted | API root |
| --- | --- | --- | --- |
| GitHub | `github.com` | GitHub Enterprise Server | `https://api.github.com`, `https://<host>/api/v3` |
| GitLab | `gitlab.com` | GitLab CE/EE | `https://<host>/api/v4` |
| Gitea | `gitea.com` | any Gitea 1.18+ | `https://<host>/api/v1` |
| Forgejo | `codeberg.org` | any Forgejo | `https://<host>/api/v1` |
| Bitbucket Cloud | `bitbucket.org` | no (Data Center is [a forge of its own](additional-forges.md#bitbucket-data-center)) | `https://api.bitbucket.org/2.0` |
| Azure DevOps Services | `dev.azure.com`, `<org>.visualstudio.com` | no (Azure DevOps Server unsupported) | `https://dev.azure.com/<org>/<project>/_apis/git/repositories/<repo>` |

GitHub uses REST for lists, detail, diffs, comments and checks. GraphQL answers
what REST leaves out: how the review and the checks of each listed PR stand
(and a search result's branches), in one query per list page, and
`reviewThreads`, because the REST review-comment endpoint does not expose
resolution state. When the list query is refused or fails, the rows stay as
REST gave them. For review threads the client falls back to grouping REST review comments
by reply chain only for HTTP 401, 403 or 404, or when GitHub supplies no thread
data and all GraphQL errors are `FORBIDDEN`, `NOT_FOUND` or `INSUFFICIENT_SCOPES`.
REST marks all threads unresolved. Other errors, including `RATE_LIMITED` in
HTTP 200 responses, and incomplete thread data fail the read so resolved
threads stay resolved.
A thread with more than 100 comments sets the page's `has_more`.

GitLab uses REST v4 throughout. Pipelines and their jobs are mapped onto the
normalised checks shape; merge-request discussions become threads. The merge
request object carries no line totals, so `get_pr` sums the `/changes` diffs
once and reports the real additions and deletions (`line_counts_known` is
`true`). A line is counted by its first character inside a hunk, so content
that itself begins `+++` or `---` is an added or removed line rather than a
file header. When GitLab answers with `overflow: true` the changes list was cut
off, and a change marked `collapsed` (a shortened patch) or `too_large` (an
omitted one) is incomplete too; a partial sum would be a wrong number, so the
totals stay unknown and the UI and the agent handoff say so.

Gitea and Forgejo share one client. Forgejo is API-compatible for everything the
PR view needs. Three differences are handled explicitly:

- the API has no review threads, so each inline comment is a thread of its own,
  with its own file, line and side, resolved when the server names a `resolver`;
- `mergeable: false` also means a draft or a check still running on the server,
  so it reads as unknown and never as a conflict;
- there is no nested-reply endpoint, so a reply is posted as a general PR
  comment. `capabilities().nested_replies` is `false`, and the UI can say so.

Bitbucket Cloud uses API v2. It accepts an Atlassian API token as HTTP Basic with
the account's Atlassian email and the token as the password (the documented API
token form), or a workspace/project/repository access token as Bearer.
Atlassian retired app passwords in July 2026, so they are no longer offered; a
form with an email creates an API token, and an empty email creates an access
token. An API token needs the `account` (OAuth) / `read:user:bitbucket` (API
token) scope to call `/user`. Access tokens cannot call `/user` or
`/user/workspaces`; the daemon validates them against a repository instead,
using the `repository` hint the settings form fills from the workspace's
detected Bitbucket remote (`ForgeAddAccount.repository`). When no repository
can be detected the form says so and refuses the add rather than storing a
credential it cannot prove. The client lists open PRs (`state=OPEN`; the UI
has no lifecycle filter, so merged and declined PRs are not listed) and uses
the documented `q=` filter for author, reviewer and source-branch lists, so
pagination stays server-side and pages never repeat; reviewer lists also ask
for the documented partial-response addition `fields=+values.reviewers`. The
Mine filter matches `author.uuid` and Review requested matches
`reviewers.uuid`, both taken from `/user`, as Bitbucket documents. Display
names and nicknames are not used: two accounts can share a display name, and a
token may report no nickname at all. A workspace, project or
repository access token has no user identity, so Mine and Review requested
answer `unsupported` with that reason instead of returning an empty list that
looks like “no pull requests”. A `/user` answer without a `uuid` is an error
rather than a filter by name. The PR list carries the same-origin `next` URL
the server returned as the cursor for the next page instead of rebuilding
`page=N`, so an opaque cursor keeps its filters. Learned cursors are sparse
and bounded (the 64 most recent per client), and a page whose cursor was never
learned falls back to the documented `page` parameter, so asking for a distant
page never allocates memory in proportion to its number. It reads the PR's raw
unified diff from `/pullrequests/{id}/diff` (the API redirects that to the
repository diff), rebuilds threads from the comment `parent` chain, and maps
the commit's build statuses onto checks. A root comment's `resolution` object
marks a thread resolved when the workspace reports it; otherwise threads are
unresolved. Bitbucket does have a resolve-comment endpoint
(`POST .../comments/{id}/resolve`), but this client does not call it yet, so
`resolve_threads` is `false`. A line-anchored thread takes `outdated` from the
root comment's `inline.outdated`; a file-level comment (no line anchor) is
never outdated because it has no line that could have moved. The comments page
reports `has_more` only when the last page it read still linked a `next` page;
a list that happens to end at a page boundary is not “more”. Diffs are
paginated locally. Additions, deletions and the changed-file count come from
`/diffstat`; when its five-page cap is reached while a further page exists, or
the diffstat request fails, the counts are left at zero,
`line_counts_known` and `changed_files_known` are `false`, and the UI and the
agent handoff show them as unknown rather than “+0 −0” or “0 files”.
Bitbucket does not report a credential's scopes, so the account row leaves
them unknown instead of reading GitHub's `x-oauth-scopes` header.

Azure DevOps Services uses REST 7.1. `ForgeRepoRef.base_url` carries the
organization (`https://dev.azure.com/acme`) and `owner` carries the project.
Remote path segments are percent-decoded when detected (so `My%20Project`
becomes the project name) and encoded again as path segments in requests;
decoded separators and `..` are rejected, and a name that itself contains a
`%` (a repository literally called `release%20notes`) keeps it as part of the
name and is encoded as `%25`. The legacy SSH host
`vs-ssh.visualstudio.com` derives `https://<org>.visualstudio.com` from its
`v3/<org>/...` path. Pull requests map `active`/`completed`/`abandoned` onto
open/merged/closed, but listing only asks for active PRs
(`searchCriteria.status=active`); the UI has no lifecycle filter, so completed
and abandoned PRs are not listed. Azure returns changed files per iteration
rather than a patch. The client reads the latest iteration's
`commonRefCommit` (old) and `sourceRefCommit` (new), pages the change entries,
and downloads only the files on the requested diff page through
`items?includeContentMetadata=true`, using `contentMetadata.isBinary` to mark
binaries. A PR from a fork names the fork in `forkSource.repository`: the old
side is read from the target repository and the new side from the fork, where
its source commit exists. A 404 for a side the change says exists is an error,
not an absent file, because it means the wrong repository or commit was read.
A page holds at most eight files: the worst case is two content
reads per file plus the two metadata reads, eighteen requests, which fits the
UI's ten-second deadline inside the default 120-requests-per-minute account
budget even when the local token bucket is empty. Files whose change keeps
their bytes (a pure `rename`, `branch` or `merge`) download nothing, and at
most six content requests run at once. A per-request cache avoids downloading
a blob twice. The PR detail only counts changed files from the
iteration metadata; it never downloads contents. When the iteration or its
change entries cannot be read, or a 200 omits the `changeEntries` collection,
`changed_files_known` is `false` and the UI shows the count as unknown; an
empty `changeEntries: []` is a real zero and stays known.
`/pullrequests/{id}/threads` supplies both general
comments and inline threads; a 200 whose body lacks its `value` collection is
an error, not an empty discussion, while `value: []` is a valid empty list.
Thread statuses `fixed`, `closed`, `wontFix` and `byDesign` are resolved.
Replies parse the caller's thread id (which goes into the request URL) and
comment id (which goes into the JSON body) as positive 32-bit integers before
either is used, so a malformed id returns `InvalidRequest` and sends nothing.
Checks are PR statuses plus policy evaluations requested with
`api-version=7.1-preview.1`; the project id comes
from the PR's `repository.project.id`. Both endpoints always send a `value`
collection, so a 200 whose status or policy body lacks one is an error rather
than an empty result; a valid `value: []` really is empty. If the status, iteration or
policy-evaluation request
fails, the whole checks request fails instead of reporting the surviving green
rows as passing: a branch gate that could not be read is never a pass.
Statuses carry an optional `iterationId`: PR-level statuses (no iteration) and
those for the current iteration are kept, so a failure from an earlier push
cannot outlive the code it tested. Each policy evaluation is a separate row keyed by its evaluation
and configuration ids, so two configurations with the same display name do not
collapse into one; `configuration.isBlocking` marks required rows; and a
policy outcome wins only over a *status* with the same name. Change types are
matched as exact tokens (`add`, `edit`, `rename`, `delete`, `undelete`, ...),
so `undelete` restores a file instead of reading as a deletion. Commit pages
follow the server's `x-ms-continuationtoken` through `continuationToken`, not
`$skip`. A PR's browser URL comes from `_links.web`; a response without it
(an older API or a projection that omits links) falls back to
`<repository.webUrl>/pullrequest/<id>`, or to the base URL, project and
repository when the repository object names no web URL. That fallback encodes
the project and repository as path segments, so a repository literally named
`release%20notes` links to `release%2520notes` instead of a space. Additions
and deletions are unknown for Azure PRs (`line_counts_known` is `false`): the
API does not report line counts without downloading every file, and the detail
request deliberately does not do that, so the agent handoff says the counts are
unknown instead of “+0 −0”. A file diff's totals count every added or removed
line inside a hunk, including content that itself begins `+++` or `---`; only
the file header before the first hunk is a marker.

Azure DevOps Server is not supported: it uses a different API and hosts, and this
build only detects and speaks the cloud service. Bitbucket Data Center has its
own client and accounts; see [additional-forges.md](additional-forges.md).

Diffs for Gitea/Forgejo are fetched as the raw unified patch (`pull/<n>.diff`)
and parsed locally, which works across versions and does not depend on a newer
JSON files endpoint. If that endpoint fails the client falls back to
`pull/<n>/files`. Bitbucket returns its patch from
`/pullrequests/{id}/diff`; Azure is described above. Azure's unified diff is
built from the two file versions rather than from line slices: lines keep
their terminators, so a CRLF-to-LF change is visible; a line without a final
newline is followed by `\ No newline at end of file`; and `/dev/null` is used
only when the path is absent on that side, so an existing empty file is not a
new or deleted file.

## Detecting a repository

`ForgeDetectRepo` reads the workspace's git remotes and returns the forge,
owner, repository and base URL. It understands:

```
git@github.com:owner/repo.git
git@github.com-work:owner/repo.git
ssh://git@ssh.github.com:443/owner/repo.git
ssh://git@altssh.gitlab.com:443/group/repo.git
ssh://git@gitlab.example.com/group/subgroup/repo.git
https://user:token@gitea.example.com/owner/repo.git
git://codeberg.org/owner/repo
git@bitbucket.org:workspace/repo.git
git@ssh.bitbucket.org:workspace/repo.git
ssh://git@ssh.bitbucket.org/workspace/repo.git
https://user@bitbucket.org/workspace/repo.git
git@ssh.dev.azure.com:v3/org/project/repo
git@vs-ssh.visualstudio.com:v3/org/project/repo
https://org@dev.azure.com/org/project/_git/repo
https://org.visualstudio.com/project/_git/repo
https://org.visualstudio.com/DefaultCollection/project/_git/repo
```

Credentials in an HTTPS remote are stripped before anything is stored or logged.
Local paths and file remotes are rejected. Azure DevOps remotes keep the
organization in `base_url` and the project in `owner`; the browser URL inserts
the `_git` segment. Azure DevOps path segments are percent-decoded
(`My%20Project`) and validated (a decoded separator, `..` or an empty segment
is rejected) because they are encoded again in requests; a literal `%` is part
of the name (`release%20notes` becomes `release%2520notes`). Every other forge
keeps its long-standing lenient path handling: a double slash such as
`https://gitlab.com/team//repo.git` resolves like `team/repo`.

An ssh alias named after a well-known host plus a suffix (`github.com-work`, the
usual setup for two accounts) is that host. This applies to ssh remotes only, and
only while the suffix has no dot, so it cannot be a real host name; the token
still goes nowhere but to the forge the alias is named after.

Any other unknown host is never guessed, because an ssh alias such as `work`
could send a token to the wrong server. Declare custom hosts in
`<data-dir>/forge-hosts.json`:

```json
{
  "hosts": [
    { "host": "ghe.example.com", "forge": "github", "base_url": "https://ghe.example.com" },
    { "host": "gitlab.example.com", "forge": "gitlab", "base_url": "https://gitlab.example.com" },
    { "host": "work", "forge": "gitlab", "base_url": "https://gitlab.example.com" },
    { "host": "code.example.com", "forge": "forgejo", "base_url": "https://code.example.com" },
    { "host": "ado", "forge": "azure_devops", "base_url": "https://dev.azure.com" }
  ]
}
```

`host` is the name that appears in the remote (or the ssh alias), lowercased;
`base_url` is required and is the public web URL without a trailing slash. An
Azure DevOps base URL may include one organization or `DefaultCollection`
segment (`https://dev.azure.com/acme`,
`https://acme.visualstudio.com/DefaultCollection`). A `bitbucket` or
`azure_devops` host may only be declared for the cloud services; Azure DevOps
Server is rejected when the host file is read because its API differs, and a
Bitbucket server is declared as
[`bitbucket_data_center`](additional-forges.md#bitbucket-data-center). A file rein cannot read as
a whole (a typo, a missing `base_url`) is ignored with a warning in the log, so
only the well-known hosts apply until you correct it and restart rein; rein
never changes the file. The well-known hosts
`github.com`, `ssh.github.com`, `gitlab.com`, `altssh.gitlab.com`,
`codeberg.org`, `gitea.com`, `bitbucket.org`, `ssh.bitbucket.org`,
`dev.azure.com` and `ssh.dev.azure.com` are preloaded and can be overridden, and every `<org>.visualstudio.com` host is recognised as
Azure DevOps.

The data directory is `$REIN_DATA_DIR`, or the platform default
(`$XDG_DATA_HOME/rein`, `~/Library/Application Support/rein`,
`%APPDATA%\rein`).

## Accounts and tokens

`ForgeAddAccount` validates a token against the forge before storing it, records
the discovered login and reported scopes, and returns the account. It also
carries an optional `repository` hint (the workspace's detected remote); for
Bitbucket access tokens the daemon validates against that repository, because
`/user` and `/user/workspaces` are unavailable to them. Several
accounts per forge are supported (work/personal, or two GHES hosts); every
request may name an `account_id`, and the daemon picks the only account whose
forge and base URL match when it is omitted. For Azure DevOps the legacy
`https://<org>.visualstudio.com` and
`https://<org>.visualstudio.com/DefaultCollection` forms name the same
account, so a remote spelled either way resolves an account added with the
other. The UI's account lookup applies the same equivalence: trailing slashes,
host case and the `DefaultCollection` segment's letter case are ignored, so a
`DefaultCollection` checkout enables the PR view for an account added without
the segment and the other way round.

Tokens are stored with the OS keychain under service `rein-forge` and account
id when a keychain is available. Headless Linux and WSL fall back to an
encrypted file (`forge-token-<account_id>`, ChaCha20-Poly1305, `0600`). Tokens
are never written to `forge-accounts.json`, logs, events or audit entries.

### Least-privilege scopes

Use a fine-grained token where the forge offers one. The table lists the
permissions for the PR view, including comments and replies unless marked
read-only.

| Forge | Scopes |
| --- | --- |
| GitHub (fine-grained token, read-only PR checks) | Checks: read, Commit statuses: read, Pull requests: read |
| GitHub (fine-grained token, acting on PRs) | the three above, Pull requests: write, Contents: write (merging) |
| GitHub (classic token, private repos) | `repo`, `read:user` |
| GitHub (classic token, public repos only) | `public_repo`, `read:user` |
| GitLab | `api` (or `read_api` + `read_user` for a read-only account) |
| Gitea / Forgejo | `read:user`, `read:repository`, `write:repository`, `read:issue`, `write:issue` |
| Bitbucket Cloud (API token) | Account: read, Repositories: read, Pull requests: read/write |
| Bitbucket Cloud (access token) | `read:repository:bitbucket`, `read:pullrequest:bitbucket`, `write:pullrequest:bitbucket` |
| Azure DevOps | Code: read & write (PAT) |

The Artifacts tab also needs **Actions: read** on a fine-grained GitHub token.
The other scopes in the table cover it on a classic token and on GitLab.

Grant the fine-grained token access to the repository. If one of the three
read permissions is missing, the Checks tab and badge show an error. On a
classic token, `repo` covers check runs and commit statuses.

A read-only account cannot use
`ForgeReply`, `ForgeComment`, `ForgeOpenPr` or `ForgeActOnPr`; the forge will return 403 and the
daemon reports it as an auth error instead of retrying.

Bitbucket API tokens are sent as HTTP Basic with the Atlassian account email as
the username and the token as the password. A workspace, project or repository
access token is sent as Bearer and needs no username. Azure DevOps personal
access tokens use HTTP Basic with an empty username. Bitbucket accounts record
which scheme validated (`bitbucket_api_token` or `bitbucket_access_token`) so
a restart keeps the same credential type. App passwords were retired by
Atlassian in July 2026 and are not accepted by the form or the docs. A
Bitbucket Cloud base URL must be the plain `https://bitbucket.org` origin: no
credentials, path, query or fragment, and no Bitbucket Data Center host. An Azure DevOps base URL must be plain `https://` with one optional
path segment: the organization (`https://dev.azure.com/acme`) or the legacy
collection (`https://acme.visualstudio.com/DefaultCollection`), and no
credentials, query or fragment; Azure DevOps Server hosts are rejected. Both
forges are rejected before anything is stored when the host is not the cloud
service. Neither provider's base-URL errors repeat the input, because a path
or query can carry a secret; Atlassian's `ATATT…` and `ATBB…` token prefixes
are redacted from error messages like GitHub's and GitLab's, including when
they appear quoted inside a JSON error body.

The daemon compares the scopes the forge reports with the least-privilege set
and surfaces extras in the account row (`ForgeAccount.scopes`), so an
over-broad token is visible rather than silent.

### GitHub OAuth device flow

GitHub is the only supported forge with a device authorization grant.
Register an OAuth app (no callback URL is needed for the device grant), then
start the daemon with:

```sh
export REIN_GITHUB_CLIENT_ID=<client-id>
```

The daemon starts the grant, shows the verification URL and user code, and polls
with the interval GitHub returns (`authorization_pending`, `slow_down` handled).
The default scopes are `repo read:user`; public-only use can pass
`public_repo read:user`. Tokens obtained this way are recorded with source
`oauth_device`.

GitLab does not offer a device grant for this use case, and Gitea/Forgejo have
no OAuth device flow in their public API. Bitbucket Cloud and Azure DevOps use API
tokens, workspace/project/repository access tokens or personal access tokens
instead.
`capabilities().device_flow` is `false` for all of them.

### Importing from gh or glab

`import_gh_token` and `import_glab_token` read an existing token from
`gh auth token` / `glab auth status --show-token`. They are never called at
startup. The daemon only imports after the user explicitly chooses "import from
CLI"; the result is recorded with source `gh_cli` or `glab_cli`. If the CLI is
missing or has no token, the error is reported and nothing is stored.

The CLI runs without a terminal, stdin or prompts (`GH_PROMPT_DISABLED=1`), and
is stopped after 15 seconds: a keyring that waits to be unlocked fails the
import with that hint instead of holding the request. Every import and refresh
names the account's host as `--hostname` (`github.com`, `gitlab.com`,
`ghe.example.com`, with a port when it has one), and the CLI never sees
`GH_HOST` or `GITLAB_HOST`, so a CLI default can never hand over another
instance's credential. Only an `https` address is imported: the CLIs keep one
token per host whatever the scheme. A failed CLI is a failure even when it
printed a token, and nothing a CLI printed ever reaches an error or a log.
Both glab output formats are read: `Token: …` and the current
`Token found in <source>: …` on stderr.

A token imported from glab is sent as `Authorization: Bearer`: after
`glab auth login` in the browser it is an OAuth token, which GitLab does not
accept in `PRIVATE-TOKEN` (personal access tokens work as Bearer too). A pasted
GitLab token keeps `PRIVATE-TOKEN`.

glab's OAuth tokens expire after about two hours, and glab refreshes its own
copy. When the forge rejects the token of an account imported from `gh` or
`glab` (any read: PRs, issues, repository details, a handoff), the daemon reads
the CLI's token again, at most once a minute per account. A changed token
replaces the stored one only after the forge says it belongs to the account's
own user; then the client is rebuilt and the read is retried once. A CLI now
signed in as someone else is refused with that name. Otherwise the error says
to run `gh auth login` or `glab auth login`.

## Capability matrix

`ForgeListAccounts` returns one `ForgeCapabilityEntry` per forge. Clients should
read the flags instead of assuming all forges behave alike. The list only ever
names forges; Linear is not one, so its capabilities travel in the response's
optional `linear` field. A client built before that field existed keeps reading
the forge list unchanged, and an older daemon's response (with no `linear`)
means Linear is simply not offered. Jira's capabilities travel in its own
`JiraAccounts` answer; a daemon without Jira refuses `JiraListAccounts`, and the
Issues page then offers no Jira.

| Capability | GitHub | GitLab | Gitea | Forgejo | Bitbucket Cloud | Azure DevOps |
| --- | --- | --- | --- | --- | --- | --- |
| OAuth device flow | yes | no | no | no | no | no |
| Review threads | yes | yes | yes | yes | yes | yes |
| Resolve threads | yes | yes | no | no | yes | yes |
| Merge | yes | yes | yes | yes | yes | yes |
| Approve | yes | yes | yes | yes | yes | yes |
| Request changes | yes | no | yes | yes | yes | yes |
| Close | yes | yes | yes | yes | yes (final) | yes |
| Reopen | yes | yes | yes | yes | no | yes |
| Start a thread on a fork's PR | yes | yes | yes | yes | no | no |
| Nested replies | yes | yes | no | no | yes | yes |
| Inline review comments | yes | yes | yes | yes | yes | yes |
| Checks / statuses | yes | yes (pipelines/jobs) | yes | yes | yes (build statuses) | yes (statuses + policies) |
| Pipeline view | no | yes | no | no | no | no |
| Server-side diff pagination | yes | yes | no | no | no | no |
| GraphQL used | yes | discussion changes only | no | no | no | no |
| Re-run failed checks | yes (check suites) | yes (pipeline retry) | no | no | no | no |
| Conditional PR poll | yes | no | no | no | no | no |
| Pull request actions | yes | yes | yes | yes | no | no |
| Pull request discussion changes | yes | yes | yes, except resolving | yes, except resolving | no | no |
| CI artifacts | yes | yes (job artifacts) | no | no | no | no |
| Issues read | yes | yes | yes | yes | no | yes (Issue/Bug work items) |
| Issues write | yes | yes | yes | yes | no | yes |
| New issues | yes | yes | yes | yes | no | yes |
| Issue labels | yes | yes | yes | yes | no | yes (tags) |
| Issue assignees | yes | yes | yes | yes | no | yes (one) |
| Issue close reason | yes | no | no | no | no | no |
| Issue linked PRs | yes | yes | no | no | no | yes (relations) |

The conditional PR poll is what the thread watch uses on GitHub: every read of
`GET /pulls/{n}` revalidates with `If-None-Match`, so an unchanged detail comes
back as a `304` and costs no second API request. A `304` is answered from the
body the account client's cache holds, which may be newer than an individual
watch's snapshot because the checks poll, the badge and the PR page share the
same client; the watch therefore takes its snapshot from that body and never
from its own earlier read. The other forges read the PR every time, which
spends more of their request budget for the same two-minute interval.

Diff pagination on Gitea/Forgejo, Bitbucket Cloud and Azure DevOps is applied
locally: the provider's diff (or changed-file list) is read and sliced by
`page`/`per_page`, and `has_more` reports whether more files exist.

## Issues

The Issues page reads the tracker behind every visible project's forge
remote, grouped by the account the daemon reads it with. Every read and write
names that account, so two connections on one forge (for example a company
GitHub Enterprise host and github.com) each use their own credential. When
two accounts serve the same host, the Projects menu offers the account choice
per project, and listing, detail, comments, writes and links all use the
chosen one. Open/Closed and involvement filters (assigned, opened by you, mentioning you) use
the provider's own query where it has one: GitHub's issue search, GitLab's
`scope`, Gitea/Forgejo's `assigned_by`/`created_by`/`mentioned_by` login
parameters (the login is read from `/user`), and Azure Boards' WIQL `@Me`
clauses. On GitHub every involvement search also carries `is:open`, the way
Assigned already did, so "Opened by me" and "Mentioning me" answer the same
kind of question rather than mixing in closed issues. GitHub's plain issue
collection mixes in pull requests: when they crowd the first page, the list is
read from the issue search instead, and from further pages of the collection
when search is refused or rate limited. A tracker that cannot
support a filter or action does not advertise
it: the page hides the Mentions tab, the labels editor and the close-reason
picker rather than sending a request the tracker will refuse. The search box
asks the tracker (`is:issue`, `search=`, `q=`, WIQL `CONTAINS`), and **Load
more** reads the next page. A page that fails leaves its continuation alone,
so **Load more** can try the same page again; hiding a project or changing an
account starts a new listing, and a page that arrives late for the old one is
dropped instead of adding rows from a project that is no longer shown. So is one
asked for before the list was read again, and a page that is refused takes the
tracker's rows before it along. A Linear or Jira page also says which account and
team or project it was read from (`from`): when a project was mapped anew on another
device, its rows are not taken under the old account's name. The page reads the mapping
again, and then the list. The
listing is identified by its accounts and its Linear teams or Jira projects, so
switching an account cannot page the old account's rows. A
project whose repository no connected account serves is named in the page
("No GitHub account matches this repository") rather than silently missing;
when the account list itself failed to load, the page shows that error and says
nothing about matching accounts. Bitbucket projects get only their own note.
Saving an edit refreshes the list behind the open issue, as many pages deep as
it was, and a page still on its way then is part of that. Linking an issue to a
thread asks no tracker. The pane stays
mounted, and only the saved field takes the tracker's answer: an unsaved edit of
another field stays.

If a reconnect replaces the client, reopen the issue on the same computer and
account to recover unsaved fields and any Jira comment from this device. Fields
that differ from the tracker show **Unsaved changes**. Choose **Save** to apply
them or **Reset** to use the tracker's values. Leaving a restored field alone
never sends it. Posting a comment still takes a separate action. Choose the
audience again for a restored Jira Service Management comment. Check the
tracker before reposting if the connection dropped while posting. The page says
**Not confirmed** for such a change, never that it was refused, and reads the issue again.

These drafts, including internal Jira notes, use the device's local storage
without additional encryption. Removing the account in Settings clears its
drafts on that device.

A comment or reply that was not posted is kept on this device, for issues and
pull requests alike, by account and place, for 30 days. It is there again after
a look at something else or a restart, and gone once it is posted or its account
is removed.

Bitbucket Cloud exposes no issues: Atlassian removed its native issue tracker
API in August 2026, so its capability row is false, a request answers
`unsupported` with that reason, and each project whose remote is Bitbucket
shows that note in the Issues page instead of sending a request. Azure DevOps
has no issue collection separate from Boards, so this surface reads work items
of type `Issue` and `Bug`, discovered from the project's own type catalogue
(`_apis/wit/workitemtypes`). A team project's name may contain a space, so it
is percent-encoded as one path segment (`Platform%20Team`) in every API path
and in the fallback browser link; form encoding's `+` is a literal plus in a
path and would 404. A process need not define both: Basic has no
`Bug`, Scrum has no `Issue`, and a type whose states endpoint answers 404 is
skipped as long as one type remains. States are read per type from
`_apis/wit/workitemtypes/{type}/states`; the state's category, not its name,
decides whether an item is finished (`Done` on Scrum, `Closed` on Agile), and
a type's own categories decide the state it moves to when closing or
reopening. WIQL filters type and state together, so a closed `Issue` and a
closed `Bug` each use that type's own finished state names. Tags are shown as
labels. A closed item's `closed_at` is `Microsoft.VSTS.Common.ClosedDate` (or
the state-change date), never the last edit.

Each row comes from the tracker. GitHub's `/issues` list also returns pull
requests, so those rows are removed. Issue detail shows the body, state,
labels, assignees, comments and the pull requests the tracker reports
(GitHub's timeline, GitLab's related merge requests, Azure's
`vstfs:///Git/PullRequestId` artifact links). GitHub's timeline is paged: the
read follows its `Link` header for up to ten pages, but only while the next
link stays on the API's own origin, because a GitHub Enterprise host or a proxy
could name another host and receive the account's credentials. Pull requests
are deduplicated by their URL, so two repositories whose pull requests share a
number are both kept. An Azure link names its own
project and repository ids, which are resolved to that repository's web URL,
so a pull request in another repository links there rather than to the
checked-out one. Comment paging carries the provider's continuation through
`ForgeListIssueComments.cursor` and `ForgeIssueCommentPage.next_cursor`
(GitHub's page number, GitLab page numbers, Azure's
`continuationToken`); the discussion offers **Load more comments** until the
tracker stops returning one. When the issue is read again, after an edit that was
refused for instance, the loaded pages stay on screen and are read again too; a
page asked for before that read is dropped. Gitea/Forgejo's issue-comment endpoint does not
page: its swagger lists only `owner`, `repo`, `index`, `since` and `before`,
and it ignores `limit`/`page`, so every read returns the whole discussion as
one complete page with no continuation. Gitea/Forgejo labels do page, so the
label catalogue is still read page by page. A Gitea server caps every page at
its own `MAX_RESPONSE_ITEMS`, which may be smaller than the 50 rows this client
asks for, so a short page is not treated as the last one: a next-page `Link` is
authoritative, `X-Total-Count` bounds the listing, and without either the client
keeps going until an empty page. The same rule applies to the issue list's
`has_more`; a count alone may ask for one extra page rather than stop before the
last row.

Writes are `ForgeCommentIssue` and `ForgeUpdateIssue`: comment, title, body,
labels, assignees, and close/reopen. Gitea/Forgejo replace labels through
`PUT /repos/{owner}/{repo}/issues/{index}/labels` with label ids, not through
the issue PATCH body. Gitea accepts a label owned by the repository or by the
organization that owns it. The labels already on the issue are read from the
issue's own label list, which a repository-scoped token can read, and a name
that is not applied yet is looked up first in the repository catalogue, which
the same token can read: those labels keep working. Only names the repository
catalogue does not carry are looked up in `GET /orgs/{org}/labels`, which
needs an organization-scoped token. When that organization catalogue answers
`403`, the repository labels still resolve and the organization labels are
left out of the lookup. The label replacement is refused when any requested
name cannot be resolved: nothing is sent to the label endpoint, and the error
names the label so the person can create it on the repository or connect an
account with organization access. The refusal comes after the issue PATCH,
though, so the other fields in the same update (title, body, state, assignees)
were already sent and may already be saved. The daemon only sends the fields
the caller named, so an edit never clears the others. GitHub closes with a
`state_reason`, and a duplicate close also sends `duplicate_issue_id`; the UI
collects the duplicate's number, and the daemon reads that issue so it can
send GitHub's 64-bit issue id, which is not the number. GitLab, Gitea/Forgejo
and Azure record no reason and never receive one. Only the project's
designated remote (`origin`, or its first forge remote) is writable: a fork
whose `upstream` is the parent can read the parent but not write to it. An
issue read through a repository no registered project checks out is marked
read-only and every write is refused. Ownership runs off the async runtime;
reads may reuse a brief cache, but every write scans the checkouts again, so
removing a project or repointing `origin` stops the next write immediately.
Requests that read are a paired device's `view` scope; comments, edits, new
issues, saved filters and links need `approve`; connecting Linear or Jira needs `admin`.

### New issues

**New issue** files one on the tracker with a title, description, labels and
assignees (`ForgeCreateIssue`, `LinearCreateIssue`, `JiraCreateIssue`). It offers each visible
project's own repository, its Linear team and its Jira project, and the same ownership rule as
every other write applies. The button needs the tracker's `create` capability,
which an older daemon does not send. The draft stays when the tracker refuses it, and on the
device when the page is left. When no answer came back, the dialog says that the issue may already be
filed, also the next time it opens.

Linear and Jira issue pages name the account and team or project they came from in `from`.
Keep the page's `next_cursor` intact. If the project mapping changes, refresh the list from the
first page. A cursor from an older daemon also needs a fresh first page.

When the hello reports `issue_create_expectations` and the tracker reports `expected_destination`,
a new issue can include `expected` with the selected `account_id` and `team_id` for Linear or
`jira_project_id` for Jira. A change gives `conflict` before the tracker receives the request.
Review text keeps the indentation of the first line of a pasted block.

| Tracker | How it is filed |
|---|---|
| GitHub | `POST /repos/{owner}/{repo}/issues`. Without push access GitHub files the issue and drops its labels and assignees, so rein names what was left out. |
| GitLab | Labels by name; assignees are resolved to project member ids first. |
| Gitea / Forgejo | Labels are resolved to ids first, as for an edit. |
| Azure DevOps | A JSON Patch to `workitems/$Issue`, or `$Bug` when the process has no `Issue`. One assignee. |
| Linear | `issueCreate` in the project's team. Labels come from the team, then the workspace. One assignee, by display name, full name or email. |
| Jira | `POST /rest/api/3/issue` with the type you pick (`Task`, else the first, when none is named). Labels are created as needed and cannot contain spaces. One assignee, by display name, or by email when they do not hide it. |

Names are resolved before the request that files the issue, so an unknown one
leaves nothing behind. A dropped connection or a server error after that request
does not say whether the issue exists. rein never retries it, and the message asks
you to look on the tracker before filing it again.

### Saved filters

**Saved filters** keeps the filter and search text the page shows under a name.
It stores no project or account, so one filter works in any project. The daemon
keeps up to 50 in `<data-dir>/issue-filters.json`, so every device that uses the
computer sees the same ones (`ListIssueFilters`, `SaveIssueFilter`,
`DeleteIssueFilter`). Names are unique without regard to case; saving under a
taken name replaces that filter. A file that cannot be read is left alone: saving
fails instead of overwriting it.

### Issue tools for agents

Agents can use issues through rein's MCP server when you allow it
([mcp.md](mcp.md#optional-tools-for-full-access-turns)). They use the connected
accounts and never a tracker CLI. A tool reaches the workspace's remotes, the
Linear team and Jira project of the thread's project, and issues already linked to the thread. An
issue is named by its web address, `owner/name#12`, a number when the workspace
has one remote, or `ENG-123` (Linear or Jira). With more than one tracker, listing
and filing need `tracker`, so an issue is never filed in the wrong place by a guess.

Writes keep the page's ownership rule: a fork's `upstream` can be read, not
written to. GitHub's issue endpoints also accept pull request numbers, so each
write reads the issue first and refuses a pull request. Closing a Linear issue
moves it to the team's first `completed` state, or `canceled` for not planned, and
reopening picks the first `unstarted` one. An issue already open or closed as asked
keeps its state.

When two accounts serve the same host, the tools cannot choose between them for
an issue that is not linked to the thread yet; they say so instead of guessing.

### Linear

Settings → Source control connects a Linear workspace with a
personal API key. The daemon validates it with a `viewer` query, stores it in
the OS keychain or the encrypted secret file, and never returns it;
`LinearAccount` carries only the workspace name and email. Choose a team per
project there; the Issues page lists that team's issues beside the project's
forge issues (GraphQL `issues` / `searchIssues`, cursor paging, workflow
state families), shows their comments and lets you comment
(`commentCreate`) or file a new issue (`issueCreate`). The search document passes the team through
`searchIssues`'s own `teamId` argument (typed `String`), while the list keeps
it in the team filter (typed `ID`). Linear's `duplicate` workflow state is a
closed family, like completed and canceled. Linear issues can be linked to
threads like forge issues. Opening an issue makes one detail read; that read
already carries its team, so the ownership check needs no second request, and
a comment checks ownership with a one-field `issue { team { id } }` query.
A team may be attached to more than one project, so write access survives
removing one of them: the check asks whether any matching mapping belongs to a
project that still exists, not just the first mapping.
What Linear can do arrives in `ForgeAccounts.linear` (a `ForgeCapabilities`),
separate from the forge rows, so the page reads it like a forge row instead of
assuming a fixed set of actions without widening the forge list for older
clients. A Linear issue whose team is not attached to a project is read-only;
the UI says so and points at the project's team setting, while a forge issue in
a repository no project owns keeps the repository-ownership note. Settings →
Source control keeps a failed account or team load on the page and names the
reason, the way the forge settings do, rather than showing it as "no workspace
connected".

### Jira Cloud

Settings → Source control & issues connects a Jira Cloud site with an Atlassian
email and a classic API token (one without scopes; a scoped token only works
through another address, which rein does not use). The daemon checks it against
`/rest/api/3/myself`, stores it in the OS keychain or the encrypted secret file,
and never returns it. Only `https://<name>.atlassian.net` is accepted, and
redirects are not followed, so the token reaches no other host. Jira Data Center
is not supported. Connecting the same site and email again replaces the token.

Choose a Jira project per rein project there. The Issues page lists its issues
beside the project's others, and lets you read, search, file, edit, move, comment
on and link them. An issue whose Jira project is not attached to a project on this
computer is read-only.

- **Comments in Jira Service Management are internal or public, and you choose.**
  In a service project, a public comment goes to the customer. The page starts with
  neither chosen and asks again for each comment; an agent must pass `visibility`.
  Each comment shown says which it is.
- **A refusal is final.** Such a comment goes only through
  `POST /rest/servicedeskapi/request/{id}/comment`, which always carries `public`.
  Jira's ordinary comment endpoint would make it public, so rein never falls back to
  it: not when the request is refused, not when the issue is no customer request, and
  not when Jira does not say what kind of project the issue is in. rein also checks
  the audience Jira stored and says so if it is not the one you chose. After a dropped
  connection the message asks you to look in Jira before posting again.
- **Everywhere else a comment has one audience**, and a `visibility` is refused, so
  nobody believes a comment is private when it is not.
- **Status.** Jira's workflow decides the moves. The page lists them. An agent's
  `issue_set_state` takes the only move that opens or closes the issue; with several
  (Resolved, Declined) it must name one in `status`. A move whose screen has required
  fields is refused by Jira with their names.
- **Text.** Jira stores documents, not Markdown. rein converts both ways. A description
  with something Markdown cannot hold (an image, a table, a mention) is shown but not
  editable, so an edit never removes it. Service desk replies are sent as wiki markup.
- **Search** takes words, not JQL. **Linked pull requests** are the ones linked to the
  issue by address; Jira's development panel has no public API.

### Thread links

`LinkIssue` stores the tracker scope and provider issue id in the journal, so
a link survives a restart. A Linear or Jira link also stores the issue's human
identifier (`ENG-123`) and its title at link time, so a failed refresh still
names the issue instead of falling back to Linear's internal id, whether
Linear is unreachable or reports the issue missing (a 404, a `NOT_FOUND`
error, or an "Entity not found" message); a link made before those were stored
is labelled "Linear issue". A rejected key, a missing permission or a rate
limit keeps its own message even when it says something was "not found". A
forge link stores no copy of the title: its readable `owner/repo#12` already
names it, and the title stops showing once access to the repository is gone. `ThreadIssues` reads
each linked issue live and reports a failed read as an error rather than a
stale row. The thread header's linked-items panel shows issues beside pull
requests with open and unlink, and names each issue by its scope
(`owner/repo#12`, or Linear's identifier and team), so two issues numbered
`#12` in different repositories never look alike.

## Checks, logs, re-run and commits

On open GitHub PRs, rein checks whether GitHub has a status rollup on
the proposed merge. When the merge ID matches the PR and one parent is
its head, rein reads both check runs and commit statuses from that merge.
The other parent can be a newer base tip or the proposed merge of a PR
lower in the stack. Without a usable rollup, or on a closed PR, rein reads
the head. A partial list of checks interrupts the read. The app still
identifies the PR by its actual head. Before each re-run rein verifies that the
head, base and commit running CI still match the ones used to find the suite.

Each `ForgeCheck` carries `details_url` (the page that shows the log; the UI's
"View log" is a link, never a fetch) and `required`:

- **GitHub:** a check is `required` when branch protection
  (`.../protection/required_status_checks`) or a ruleset
  (`/rules/branches/{branch}`) names it. If neither can be read with the token
  the field is `null`. Rulesets are read in full (100 rules a page, following
  `Link: next` for up to ten pages; more is an error). On a `304`, rein follows the cached page’s own link to the next page. Only a 403 or 404 on
  the first page of a source means "no access"; any other failure reading
  either source fails the check list, so a required check cannot disappear
  during an outage.
- **GitLab:** a job is required unless `allow_failure` is set. A job that is
  allowed to fail and fails or is cancelled, and a manual job that is allowed
  to fail (the usual manual deploy), read as `neutral`, as GitLab passes the
  pipeline "with warnings"; they neither fail the PR nor keep it pending. A
  blocking manual job stays `action_required`. A `canceling` job stays in
  progress until cleanup finishes and GitLab reports `canceled`. The jobs are
  read to the total GitLab states in `x-total` (and `x-total-pages`), up to
  5,000 jobs at 100 a page; a larger total, a total that changes between
  pages, a list that ends before its total, or (without a total) more than
  five pages is an error.
- **Gitea/Forgejo:** from the status-check contexts of the base branch's rule,
  read from `/branches/{branch}` (read access is enough) and, on a server whose
  branch answer predates those fields, from `/branch_protections/{branch}`
  (repository admin); otherwise `null`. Only a 403 or 404 on those reads
  means "no rule"; a 5xx, a rate limit or a malformed rule fails the check
  list, so a required check cannot disappear during an outage. Contexts are globs compiled as Gitea
  compiles them: `*` and `**` match any run of characters, `/` included, `?`
  one character, `[abc]`, `[a-z]` and `[!…]` one character of a class, `{a,b}`
  any alternative, and `\` escapes. A rule Gitea would not compile gates
  nothing; one this matcher cannot evaluate faithfully (nested braces, an
  empty or `*` alternative) makes every reported check required and keeps
  its own pending row even when all reported checks pass. The status list
  is a history (Actions posts `pending` and then `success`), so only the
  newest row of each context counts. The history is read to the total the
  server states in `x-total-count`, up to 5,000 rows; a longer history, a
  total that changes between pages, or (without a total) more than six pages
  of 50 is an error.
- **Bitbucket Cloud:** commit statuses have no required marker, so `required`
  is always `null` (unknown) rather than a guess.
- **Azure DevOps:** PR statuses are merged with policy evaluations; a blocking
  policy (`configuration.isBlocking`) is `required: true` and a non-blocking one
  `required: false`. When a status and a policy evaluate the same name, the
  policy result wins because it is the branch gate.

A required check that the branch rules name but the forge has not reported for
the head commit yet (a workflow started by another, a slow external CI, a later
matrix leg) is listed as a `queued` check with `required: true` and
`expected: true`, so "every required check passed" cannot be true before it
has run. The UI marks it "required, not reported yet". A rule that is never
satisfied keeps the PR pending, as it does on the forge.

A check list is a complete answer or an error. A failed or rate-limited read
of any source (GitHub check runs or the combined status, every page of them,
the branch rules and the workflow runs; Gitea statuses, every page, and the
branch rule; GitLab jobs and the pipeline lookup; Bitbucket build statuses;
Azure statuses and policies) fails the whole request instead of returning the
remaining rows, which were often a lone green status while CI was still
running. The read also fails if more rows remain at the page limit or a page
ends before the advertised total. A first-page 404 for the combined status
or Bitbucket statuses counts as an empty list. When GitLab denies access to
the first jobs page (403 or 404), the pipeline's own status stands in.

On GitHub, a cancelled check run that a newer `pull_request` run of the same
workflow replaced (`concurrency: cancel-in-progress`, where the cancelled jobs
can carry other names, such as an unexpanded matrix) is dropped, so it does
not fail the PR. The workflow runs (`/actions/runs?head_sha=`) are read only
when a cancelled run is present, every page of them. When the token cannot
read them at all (403 or 404: Actions disabled or no permission), the
cancelled checks stay, which reads as a failure on every poll. Any other
failure fails the check list: a one-poll outage that brought a dropped
cancellation back would otherwise look like a new failure to a watch each time
it happened. Required checks and runs of other events are never dropped.

A re-run with an expected head picks the check suites or pipeline for that
head and is refused when the PR has moved on, also when the push lands while
the runs are being read. On GitLab the pipeline must have run on that commit or,
for merged results, on a merge of it.

`ForgeRerunChecks` re-runs the failed checks and returns the refreshed checks.
The page sends the commit it shows as `expected_head`, so the rule above holds
for a person as well. A daemon says that it reads the field with
`ForgeChecks.rerun.at_head`. Without it the newest commit's checks are re-run,
and the page says so beside the button.
GitHub re-requests each check suite that has a failed run
(`POST /check-suites/{id}/rerequest`); GitLab retries the head pipeline
(`POST /pipelines/{id}/retry`, which re-queues only failed jobs). Gitea and
Forgejo (1.22 / 9) report CI as commit statuses and expose no re-run API, and
Bitbucket Cloud exposes no build-status re-run either, so `ForgeChecks.rerun`
says `supported: false` with the reason, and the UI keeps the button disabled
with that reason as its tooltip. Azure DevOps could re-queue a pipeline through
the Builds API, but that needs extra scopes; this surface marks it unsupported
and says so.

`ForgeListPrCommits` lists a PR's commits oldest first (title, body, author,
date, link) for the Commits tab; forges that answer newest first are reversed.

## Pull request actions

When GitHub cannot return all the reviews, the title, diff and checks can
still be read. The list row or the pull request's summary carries
`reviews_incomplete: true`. A known request for changes can still be shown.
The verdict stays unknown until the reviews can be read in full. A watch
keeps its last complete read and tries again. On an open PR this pauses
check notifications too. If the next read still lacks reviews, rein warns
once in the thread. A merge or close still reaches the agent. Merging,
enabling auto-merge and joining the merge queue require a complete review read.

The app shows such a verdict as **Review unknown** in the list, never as
approved or as nothing, and says so beside the reviewers. The **Approved**
filter leaves the row out; **No review shown** lists it. Merge, merge when
ready, the merge queue and a stack's merge are off with the reason, and
**Retry** reads the pull request again. Everything else, such as closing,
approving or restacking, goes on (`merge` and `mergeFromHeader` in `mayAct`).

**Open PR** on the page reads what the chosen thread has checked out, shows the
branch, the commit and the address it is pushed to, and sends them along. It
opens only on the repository the branch is pushed to, or on the one the forge
says that was forked from. An older daemon names no address, and then it works
as before.

`ForgeGetPrLifecycle` answers what the account can do to one pull request now,
and `ForgeApplyPrLifecycle` does it. Neither says anything about a forge in general: the
answer depends on the account, the repository's settings and the pull request's
state, so it is read from the forge each time and never cached by the daemon.

When the side panel supports [acting on a pull request](#acting-on-a-pull-request),
it offers merge, close, reopen and mark ready. The header offers the other actions.
Without side panel support the header offers all available actions.

`ForgePrLifecycle.actions` names every action that works now and no other, and
the PR page draws only those. When the account may merge but the pull request is
not ready, `merge_blocked` says why and the page shows a merge button that
explains it instead of one that fails.

| Action | GitHub | GitLab | Gitea / Forgejo |
| --- | --- | --- | --- |
| Merge, with the allowed methods | yes | yes (merge or fast-forward by project, squash by choice) | yes |
| Auto-merge on / off | yes | yes, while a pipeline runs | yes, while a check runs |
| Join / leave the merge queue | yes | yes (merge trains) | no |
| Draft on / off | yes | yes (`Draft:` title) | yes (`WIP:` title) |
| Close / reopen | yes | yes | yes |
| Update the branch | merge or rebase | rebase | merge, and rebase where allowed |
| Delete the source branch | yes | yes | yes |
| Revert | opens a pull request | opens a merge request | no |
| Approve held workflow runs | yes (runs of a fork) | no | no |

The `pull_request_actions` capability says whether a forge has any of this; a
client does not send either request without it, so an older daemon shows no
controls. Bitbucket Cloud and Azure DevOps answer `unsupported`. Bitbucket's merge takes no expected commit, so rein could not
promise to merge only what was reviewed.

An action always starts with a fresh read:

- An action the read no longer offers is refused, and so is a merge or update
  method the repository does not allow.
- Merge, auto-merge, joining the queue, updating or deleting the branch, and
  approving workflows act on code. They are refused once the head is no longer
  the commit the page showed, and the commit also goes along with the request
  where the forge accepts one. The GitLab rebase, the Gitea update and both of
  their branch deletions accept none, so a push in the moment between the read
  and the request is not caught there.
- A GitHub merge is the same guarded merge an agent's `pull_request_merge`
  uses. An administrator's token does not get past the branch rules on GitHub,
  and rein never sends Gitea's `force_merge`.
- A source branch is deleted only once the pull request is merged or closed,
  while the branch still ends at the pull request's own head, and when no other
  open pull request merges into it.
- Approving workflows covers only runs of a fork that wait for a maintainer. A
  run held by a deployment environment is not included, because allowing it
  deploys.
- A merge whose answer was lost is looked up before it is reported as failed.

GitLab reverts on a new branch, `revert-<commit>`, and removes that branch again
when it cannot revert. A fast-forward merge of several commits has no single
commit to revert, so revert is not offered for it. GitLab rebases in the
background: the outcome says `in_progress` and the page asks again until it is
done.

On GitHub the read is one GraphQL request, whose `viewerCan…` fields are GitHub's
own answer about permissions. It needs github.com or GitHub Enterprise Server
3.12. A fine-grained token needs Pull requests and Contents: read & write, and
Actions: read & write to approve workflows.

Reading is `view`; acting is `approve`. Every action is written to
`forge-audit.jsonl` with the account, the head and the options, and a refused one
is not.

## Changing the discussion

The pull request page edits the title, the description and comments, adds
reactions, requests reviewers, sets labels, submits reviews and resolves review
threads. `ForgeGetPrReviewTools` answers what the account can do to one pull
request and each of its comments now, and the page draws only that.
`ForgeListPrChoices` lists possible reviewers or labels for a picker, and
`ForgeWritePr` makes one change.

| Change | GitHub | GitLab | Gitea / Forgejo |
| --- | --- | --- | --- |
| Title and description | yes | yes | yes |
| Edit a comment or review comment | yes | yes | yes |
| Reactions | yes | yes | yes, on the 20 newest comments |
| Request and remove reviewers | people and teams | people | people and teams |
| Labels | yes | yes | yes |
| Review with line comments: comment, approve, request changes | yes | yes | yes |
| Resolve and reopen a thread | yes | yes | no |

Bitbucket Cloud and Azure DevOps answer `unsupported`, and their pages show no
such controls.

Each change carries what the person saw, and nothing is sent when that is out of
date:

- An edit names the text it started from. When the forge has another one by then,
  the edit is refused with `conflict`; the page keeps what was typed, shows the
  newer text, and replaces it only on a second save.
- A review names the full head commit it is of and is refused once the pull
  request has another head. Reviewing the new commit is a new decision.
- Reviewers and labels are sent as what to add and what to remove, so a change
  someone else made meanwhile stays. A label must exist; a typo does not create
  one.
- A comment is looked up on this pull request first, so the number of another
  one's comment changes nothing.

Line comments are drafts in this device's local storage until the review is
submitted, and the forge learns nothing of them before that. Each remembers what
its line said. After a push, one whose line reads differently has to be removed or
written again before the review can be submitted.

A review whose answer was lost is reported as unconfirmed and never sent again by
rein, because a second one could publish every comment twice. When only part of a
change went through, the outcome's `problem` says what is missing.

Per forge:

- **GitHub** answers permissions and reactions through GraphQL (`viewerCan…`),
  with the same version limit as the pull request actions. Listing teams needs
  `read:org`, or Members: read on a fine-grained token; without it the picker says
  that teams are missing. Edits, reviews and resolving use the same guarded
  writes as an agent's `pull_request_*` tools.
- **GitLab** has no single request for a review. rein writes the summary and line
  comments as draft notes and publishes them together; if one cannot be written,
  the others are deleted again. An approval follows with the reviewed `sha`. A
  request for changes is sent as the reviewer state, and rein checks that GitLab
  recorded it, because older servers ignore it.
- **Gitea and Forgejo** take the whole review in one request. Their API does not
  name permissions, so rein offers editing to a comment's author and to
  administrators. Forgejo cannot resolve a thread through its API; Gitea resolves
  single comments, which does not fit the one thread rein shows per review.

GitLab, Gitea and Forgejo publish every pending draft of the account with a
review. When you already started one on the forge's website, rein refuses to submit
instead of publishing it along.

Reading is `view`; changing is `approve`. The audit file records who changed what
and which comment, never the text.

## Reviewing from the Pull requests page

Viewed files, guides and saved views are kept in this device's local storage, not by the daemon or
the forge. They do not follow you to another device, and GitHub's own "Viewed" marks are separate.

**Viewed files.** Each file on the Files tab has a **Viewed** box. A viewed file folds away and is
still marked after a reload (`rein.pr-viewed.v1`, up to 4,000 files, least recently used pull
requests dropped first). The mark holds a digest of the file's diff, not the commit: a push that
leaves the diff alone keeps it, and any other shows **Changed since viewed**. A binary, omitted or
truncated patch can hide a change, so those marks also hold the head commit and end with every push.
The count covers the files loaded so far, and says so while there are more.

**Guide.** **Write guide** asks a model to put the files in reading order, in steps that say what
changes and what to check. Nothing is sent before you press it. The page names the model first: the
one chosen for rewriting prompts in **Settings → Chat**, else the agent thread's own. The request
reuses `EnhancePrompt`, so it carries that request's limits and isolation
([text-generation.md](text-generation.md)):

- It sends the title, branches, description, file list and patches, up to 15,500 characters. Small
  patches go in whole and large ones share the rest. The guide says when the model saw only part.
- At most ten diff pages are read. The head commit is read before and after them, and a push in
  between stops the request before anything is sent.
- The model names files by number. Numbers that match no file are dropped, and changed files no
  step mentions are listed as not covered.

The 20 newest guides are kept (`rein.pr-guides.v1`) with their commit, the step you were on and each
file's digest. The Guide tab and the bar above the diff say when the commit or a loaded file has
changed since. **Previous step** and **Next step** open that step's first file, loading more of the
diff when needed. A failed attempt leaves the guide before it in place.

Each guide belongs to the computer and [account](#choosing-the-account) that read the diff.
Other computers and accounts can write their own guides independently. If Rein cannot confirm
the account, refresh the pull request list before opening or writing a guide. Guides saved
without both identifiers stay hidden and age out as you write new ones.

**Filters and saved views.** Search and the checks, review and draft filters narrow the rows already
loaded. The forge is not asked, so **Load more** can bring further matches. A saved view keeps the
list, search and filters under a name, without a repository (`rein.pr-views.v1`, up to 50).

**Row actions.** Rows offer **Close** and a menu (ready, draft, reopen, close) where the daemon
announces `pull_request_actions`. Drag from a row's Close button to pick a run of rows, or hold
Shift and press the arrow keys on it; Escape cancels. A dialog lists every pull request before any
closes. They then close one at a time through `ForgeApplyPrLifecycle` with the account the page uses. A
refusal stays on its own row and the rest continue. A row that changed since the list was read is refused, and nothing
is sent for it. When a close reports an error, the pull request
is read again, and one that is closed counts as done.

## Pull request stacks

A pull request that merges into another one's branch depends on it. `ForgeGetPrStack` reads the open
ones around a pull request, and the page shows **Stack 2 of 3** in its header with every layer to
open. Nothing is shown for a pull request on its own. Only GitHub has stacks; the other forges
answer `unsupported`.

A layer has to be a branch of the repository itself, so pull requests from a fork are left out. So
is a branch other work is collected on: the default branch, one whose rules refuse force pushes, or
one with two or more recently merged pull requests into it. rein reads up to 1000 open pull requests
and 50 layers. Beyond the first limit a stack is shown but not changed.

Both changes send `pins`: each layer's number, full head commit and base branch as the dialog listed
them. The daemon reads the stack again and refuses everything when one no longer matches. One change
runs in a repository at a time.

**Restack** (`ForgeRestackPrs`) rebases every layer onto the one below it, and the bottom one onto
the stack's base branch.

- It needs a project on the computer whose first remote is the repository, and git 2.40. It uses that
  checkout's objects and git credentials, and changes no worktree, index or local branch. Reset your
  own copy of a branch afterwards.
- All branches go out in one atomic push. Each carries the commit it must still have on the forge
  (`--force-with-lease`), so someone else's push in between stops the whole restack.
- Commits of a pull request that was squashed into the base recently are left out. When the bottom
  layer still points at that one's branch, it is moved onto the base branch.
- Refused, with nothing changed: a conflict (the message names the layer, commit and files), a merge
  commit in a layer, a layer that would have nothing left, a shallow checkout, more than 500 commits.
- Authors, dates and messages stay. The committer is you, and signatures are lost. The checkout's
  `pre-push` hook runs as for any push.

**Merge from the bottom** (`ForgeMergePrStack`) merges the layers up to the one you choose, one after
the other. Each is the same guarded merge as [above](#pull-request-actions).

- Before the first merge it checks every chosen layer for new commits, drafts, conflicts and a merge
  queue. A queue takes one pull request at a time, so a stack does not merge through one here.
- Before each later merge it points that layer at the base branch, waits for GitHub to work out
  whether it can merge there, and checks its commit and base again. It never rebases a layer, so
  only commits you saw are merged.
- Several layers can use a merge commit or a squash. A rebase merge would add the lower layer's
  commits twice, so it is offered for one layer only.
- It stops at the first layer that does not merge. A layer whose required checks or review have to
  run for the new base stops it too; merge the rest once they are done.
- The layers left on top of a merged one are pointed at the base branch. After a squash, restack them.

`ForgeStackOutcome` lists each layer as done, unchanged, failed, unconfirmed or not started, with the
reason. Unconfirmed means the change was sent and its answer was lost, so look at the pull request
before trying again. A change that was refused before it did anything is an error instead. Closing
the dialog or the app does not stop a change that is running.

Reading is `view`; both changes are `approve`. `forge-audit.jsonl` gets `stack.restacked` with the
old and new commit of every layer, `pr.retargeted`, and `pr.merged` for each merge. A token needs
what [pull request actions](#pull-request-actions) need.

## Choosing the account

Repository information belongs to the account that read it. Removing the
account discards its cached repositories and checks watches. An answer still
on the way cannot bring them back. Linear and Jira reads also check that
the account and the project's choice still match when the answer is sent.

When several accounts on one computer serve the repository, such as a personal and a work login on
github.com, the list's header has an **Account for owner/repo** menu. As on the Issues page, the first
match is used until you pick another. The pull request and its comment box then say whose account it
is.

- **One account for everything.** The list, the pull request, its comments, checks, commits, diff,
  artifacts and guide, and every change made from the page name that account's id. The daemon refuses
  an id it does not know or that is for another host. Requests wait for account discovery. If it
  fails or finds no match, rein keeps any saved account id. Without a saved id, the daemon can
  resolve a single match and refuses ambiguous requests.
- **Kept per repository and computer** on this device (`rein.pr-accounts.v1`). An open page keeps
  its account when another window picks a different one.
- **A chosen account that is gone is not replaced.** When other accounts match, the page asks
  which one to use and sends nothing until you choose.
- **Switching starts afresh.** The rows and page reached belong to the account that read them, and an
  answer that arrives late for the one before is dropped. A write already sent stays with the account
  that sent it. The same write as another account is refused while it is on its way. A question
  about closing rows is answered with the account it was asked for.
- **Pushed checks** do not say which account read them. With several accounts the page takes an
  update as a sign to read the checks again with its own.

Viewed marks and a started review stay with the pull request, not the account. A review is sent with
the account the page shows when you submit it.

`ForgeOpenPr` has no account field, so **Open PR** is disabled on this page while several accounts on
the computer in front match. **Link pull request…** and the thread's git actions do not name one
either, and the daemon refuses them there.

## Through another computer

The Pull requests page can read and act on a repository through another connected computer, for when
the one in front has no account for it. The **Computer** menu in the page's header lists the
connected computers with their matching account. It appears once another one has access. When the
one in front has no matching account and its list fails, the page offers the computers that do.

- **You choose.** Acting through a computer means acting as its account, so rein offers a computer
  and never switches to one. The choice is kept per repository on this device (`rein.pr-routes.v1`).
  Choosing the computer in front removes it. A routed pull request names the computer and account.
- **Tokens stay put.** Each request goes over this device's own connection to that computer, whose
  daemon uses its own account. `ForgeListAccounts` returns names and capabilities, never a token.
  Only pull request reads, comments, replies, check re-runs and lifecycle actions can be routed.
- **Its permissions apply.** That daemon checks this device's scopes there (`view` to read,
  `approve` to act) and writes its own audit entry. A refusal is shown and nothing else is tried.
- **Offline is an error.** A request waits up to three seconds for a reconnect, then names the
  computer. A write also needs the connection to be online when it is sent. The page reads again
  when the computer is back.
- **Writes are sent once.** Repeating a pending write on the same connection and account shares
  its result. Another connection or account must wait for it to finish. After a lost answer the
  page says the change may have been made and reads again what it would have changed, such as the
  comments after a comment, a reply or a review. rein does not send it a second time.

Work that belongs to a thread stays on the thread's computer: opening a pull request, linked
threads, watching and handing to an agent. Handing over needs an account on the computer in front,
because its daemon reads the pull request for the agent. If several there match, pick one for the
repository on that computer first. A guide's diff is read through the chosen
computer and written by the model of the computer in front.

The code is in `apps/ui/src/features/forge/route/`.

## CI artifacts

The PR page's **Artifacts** tab lists the files CI made for one commit of the
pull request, the head unless another commit is picked, and opens an HTML page
in one, such as a test or coverage report. GitHub lists them per Actions run
(up to 30 runs of a commit), GitLab per job of the merge request's own pipelines
(up to 5 of a commit, a fork's and merged results included). A list that leaves
something out says so. The `pull_request_artifacts` capability says whether a
forge has this; the other forges answer `unsupported`. All three requests need
only a paired device's `view` scope.

Everything in an artifact was written by whoever opened the pull request, so
each step has its own limit:

- **Which artifact.** `revision` must be one of the pull request's commits, and
  the artifact must come from that commit. An id of anything else in the
  repository is refused.
- **Download.** The account's token goes only to the forge. GitHub, and GitLab
  with object storage, answer with a signed link on another host; it is followed
  without the token, over HTTPS (plain HTTP only for a forge configured with it),
  and so is every redirect after it, even one back to the forge. The link never
  appears in an error. An archive over 64 MiB is refused, by its stated size
  where there is one and otherwise while it downloads.
- **Unpacking.** The archive stays in memory and nothing is written to disk. Its
  own numbers are not trusted: at most 20,000 files, and a file stops unpacking
  at 8 MiB whatever size it claims. Links, encrypted files and paths that leave
  the archive are left out. The daemon keeps the two archives opened last, until
  nobody has read them for five minutes.
- **Showing.** The page is prepared like a workspace preview
  ([html-preview.md](html-preview.md)), with files from the artifact inlined up to
  10 MiB, in the same `sandbox="allow-scripts"` frame with an opaque origin. A
  second policy ahead of the page takes away all network access: no CDN scripts,
  images, fonts or requests. A link asks before it opens in the browser.

A content policy does not stop a page's script from navigating its own frame. In
the desktop and phone apps and the hosted web app, the app's `frame-src` blocks
that; a development build in a plain browser does not. The frame stays sandboxed
either way.

A page cannot link to another page of the same artifact; pick it in the file
list. An artifact that is not a ZIP archive, or uses a compression other than
Deflate, has to be downloaded on the forge.

## Requests and events

All forge requests live in `ClientRequest` and every credential stays in the
daemon:

- `ForgeListAccounts`, `ForgeAddAccount`, `ForgeRemoveAccount`
- `ForgeDetectRepo { workspace }`
- `ForgeListPrs { repo, filter, page }` — `open`, `mine`,
  `review_requested` or `by_branch`; every forge lists open (Bitbucket) or
  active (Azure DevOps) PRs only, because the filter has no lifecycle selector.
  A row's review and check state come with the list on GitHub, its review
  state also on Bitbucket and Azure DevOps. Where the list cannot tell, the row
  says nothing: `review: "pending"` in a row means unknown, so it is not shown
  and `list_forge_pull_requests` leaves it out.
  Bitbucket applies author, reviewer and source-branch filters with the
  documented server-side `q=` language, so a page maps one to one onto a
  server page and later pages never repeat earlier rows
- `ForgeGetPr { repo, number }`
- `ForgeGetPrDiff { repo, number, page, per_page }`
- `ForgeListPrComments { repo, number }` — general comments, review threads
  (path/line/side/resolved) and reviews
- `ForgeListChecks { repo, number }`
- `ForgeGetPrLifecycle { repo, number }` and
  `ForgeApplyPrLifecycle { repo, number, expected_head, action }`; see
  [Pull request actions](#pull-request-actions)
- `ForgeGetPrReviewTools { repo, number }`,
  `ForgeListPrChoices { repo, number, kind, query }` and
  `ForgeWritePr { repo, number, write }`; see
  [Changing the discussion](#changing-the-discussion)
- `ForgeGetPrStack { repo, number }`,
  `ForgeRestackPrs { repo, number, base_branch, pins }` and
  `ForgeMergePrStack { repo, base_branch, pins, method }`; see
  [Pull request stacks](#pull-request-stacks)
- `ForgeListPrArtifacts { repo, number, revision }`,
  `ForgeOpenPrArtifact { repo, number, revision, artifact_id }` and
  `ForgeReadPrArtifact { …, path, offset }`; see [CI artifacts](#ci-artifacts)
- `ForgePrActions { repo, number }`, `ForgeActOnPr { repo, number, head_sha, action }` and
  `StartOnPullRequest { repo, number, head_sha, thread }` — see
  [Acting on a pull request](#acting-on-a-pull-request)
- `ForgeReply { repo, number, thread_id, comment_id, body }`
- `ForgeComment { repo, number, body }`
- `ForgeOpenPr { thread_id, title, body, base }` — the daemon detects the
  workspace remote, pushes the thread branch when the remote does not have it,
  then opens the PR. A `repo` with no matching workspace remote is refused before anything is pushed. With `draft`, read `summary.draft` on the answer: a forge
  that opens and drafts in two steps can finish only the first. The PR exists
  then, so it is a success, linked and audited as the open PR it is; never send
  the request again
- `ForgeHandPrToAgent { repo, number, thread_id?, target?, review_thread_id? }`

The thread header's git button (see [git-actions.md](git-actions.md)) uses
these and nothing else: `ForgeDetectRepo` for the repository (the first
detected remote, the same one `ForgeOpenPr` picks), `ForgeListAccounts` to know
whether an account can write to it, `ForgeListPrs` with `by_branch` to find the
request already open for the checked-out branch (then the button reads **View
PR**), and `ForgeOpenPr` for its last step. It asks again when the branch
changes or a chain finishes, never on a timer.

`ForgeHandPrToAgent` builds compact markdown with the PR metadata, unresolved
threads (path, line, side, author, a bounded body), failing checks and diff
stats, then either appends it to an existing thread and starts a turn, or
creates a new thread when `target` is supplied. Bodies and thread counts are
truncated so a huge PR cannot blow up the prompt. The prompt says that people on
the forge wrote the title and the quoted text, not the user; the description and
the comments are block quotes, so no line of them can pass for the user's. With `review_thread_id` the
prompt is that one conversation and which PR it is on. The reviewers are listed
with their latest verdict each: an approval after requested changes replaces
them, a later comment does not.

The Pull requests page only works with threads whose workspace has a remote for
the chosen repository. A PR goes to the thread it is linked to, else to one on
the PR's own branch; the person can pick any other thread of that repository,
and none is assumed. **Open PR** offers the threads that are on another branch
than the default one, and the base starts as the repository's default branch.
Its dialog stays with the thread and branch it was opened from: when that thread
changes branch or goes, Open waits until the person picks a thread again. The
title, base and description are kept by repository and thread until the request
is open, through a closed dialog, a failed open and a dropped connection.

The page draws what it knows while it reads ([ADR-298](decisions.md)):

- **A second visit** shows the last repository, filter, rows and place at once and reads them again behind
  them. This is kept in memory only, per computer. It goes when the app closes, when the client is replaced,
  when an account or what it may do changes, and, for that repository, when the forge refuses access to it.
- **Remembered rows and pull requests offer no action.** Each action waits until this visit has read every part
  it needs, for the same commit and base: a reply needs the conversation, a re-run needs the checks of the commit
  on screen, and a merge or an approval needs the diff on screen to be that commit's. It is asked again when you press,
  and goes to the computer and account that were on screen then, also if you switch while it is on its way.
- **Opening a row** shows its title, state, branches and author in the page's final frame. Pressing a mouse button on
  a row, or holding a finger on it for 50 ms, starts reading that pull request before the click opens it. A slow or
  metered connection skips this. A pointer that only rests on a row reads nothing, because reading a pull request
  makes the computer watch its checks for 30 minutes.
- **A refresh or reconnect keeps what is shown.** Rows, checks, commits and files stay until their
  replacement arrives. An error stays until the next answer, and Retry shows that one is on its way. A count is
  blank until it is known. A connection that resumes the same session reads nothing.
- **When the page moves to newer commits**, the earlier files stay until the new diff arrives. Until then
  nothing can be merged, reviewed, commented on by line or marked as viewed. The same holds from the moment the list or
  an event names a newer commit, and while a base branch that moved has its files read again. [When each comes back](#when-a-held-action-comes-back) is listed below.
- **Closing a pull request** returns to the list with every page from **Load more** and its place, and reads
  as many pages again.
- **Workspace remotes** are read four at a time. The first repository in order is chosen as soon as it is
  known, with the open thread's workspace first.
- **A long file** in Files shows 2,000 lines, then **Show more**. A line with a drafted comment is always there.

### When a held action comes back

An action waits for the parts in its row. They have to be read through this computer and account, and for all but the
last three rows for the commit in the header.

| Action | Comes back when these were read |
|---|---|
| Close, reopen, mark ready, approve, request changes | pull request, what the account may do, and the files if any are on screen |
| Merge | the same, and every review |
| The header's menu, stack merge and restack | pull request, their own list, and the files if any are on screen; what merges also needs every review |
| Submit a review with line comments | pull request, review tools, and the files if any are on screen |
| Comment on a line, mark as viewed | pull request and files |
| Work on this PR | as for closing it, and the folder it starts in |
| Resolve a conversation | pull request, conversation, and what the account may do |
| Re-run failed checks | pull request and checks |
| Reply, comment | pull request and conversation |
| Edit title or description, labels, reviewers, reactions | pull request and review tools, and the conversation for something in it |
| Hand to an agent | pull request, the thread's repository, and the conversation when it is handed over |

No state needs the app to be reloaded:

- **A part is slow.** Only the actions in its rows wait, until it answers or its request times out.
- **A part failed.** **Retry** stands where the part does: at the top for the pull request, in the side column for the
  actions and the review tools, in its tab for the files, checks, commits and conversation, and in the header for its
  menu and the stack. If only the files failed, those of the same commit stay and hold nothing, and those of another
  commit go.
- **Somebody pushed.** The pull request is read once for each new commit that something names. If the forge has it, the
  page says so and offers **Show them**, which reads every part for the commits there are now. That works the same when
  the head moves again before or after the press.
- **A part still names the commit before.** The pull request's own answer decides. The part is read once more, and
  meanwhile holds only the actions that need it.
- **The connection was lost.** When it is back, the checks and what the account may do are read again, and so is every
  other part in the page that had failed; the header's menu and the stack keep their button. After a sign-in or a pairing, or once a refused pull request can be read, everything is.
- **A folder's repository could not be read.** Refreshing the list, or a new connection, reads it again.

**What you type stays on this device** until the forge has it or you discard it: comments, replies, unfinished comments
on a line, changes to drafted ones, and edits of the title, the description or a comment. An unfinished line comment is
kept for its account, pull request, commit, path, side and line, and comes back there without taking the focus. When
that commit, line or conversation is gone, or could not be read, the words are listed under **Text you have not sent**
to copy or discard. They are never put on another line. After the forge refuses access, that list shows the words and
nothing else of the repository. A review started before rein kept its account is not shown until you press **It is from
this account**. Removing the account in Settings removes them. As with other unsent text, an entry is
dropped after 30 days, and only the newest 100 of each kind of store are kept.

When this device's storage is full or blocked, a line comment, or a change to a drafted one, is not added: its editor
stays open with the words and says why. Try again, or press **Keep until reload** to use it in this review anyway. A
browser tab then asks before it is closed or reloaded, as it does for a review's summary that could not be stored.

Turning a phone, or resizing the window past the phone layout, keeps the open pull request and its tab. The
Issues page keeps its rows, filter, search, place and open issue in the same way. **New issue** sends nothing until
this visit has read where the project files issues. For Linear and Jira it reads that again when you press **Create
issue**, and asks first if the team or project has changed.

Writes (`reply`, `comment`, `open_pr`, pull request actions and discussion changes, and follow-up
messages from `hand_pr_to_agent`) are appended to `<data-dir>/forge-audit.jsonl` with time,
action, account, forge, repository, PR number and non-secret metadata. The file
is local and append-only. For an action on a pull request the metadata has the commit and the
`outcome`: `done`, `refused`, `not_sent` (the forge was not reached), or `unknown` (it was sent and
the answer was lost, so it may have gone through). `<data-dir>/remote-audit.jsonl` has the same
for actions from another device, with that device.

## Acting on a pull request

A daemon whose `hello` reports `pr_actions` lets a person act on a pull request
([ADR-266](decisions.md)). A paired device needs the `approve` scope. Agents have no tool for it.

- **What is offered.** `ForgePrActions` answers which merge methods the repository and the base
  branch's rules allow (the forge's default first) and, for each action, whether it is available or
  why not: a missing permission or token scope, a draft, conflicts, a required check, another branch
  rule, a branch behind its base, a merge queue. The page shows the reason as text. While GitHub is
  still working out whether a pull request can merge, the page asks again every few seconds.
- **What cannot be told beforehand.** GitHub does not say what a fine-grained token may do, and
  Bitbucket says nothing about conflicts, checks or permissions. There the action is offered, and
  the forge's own refusal is shown.
- **The commit you saw.** Every action carries the head commit on screen. If new commits were pushed
  since, nothing is sent and the page offers to show them. The forge checks the commit itself for a
  merge (except on Bitbucket), for an approval on GitLab, and for a review on GitHub, Gitea and
  Forgejo; for the rest rein reads the head right before it writes.
- **Merging** asks for a second press, which says what it does. It counts after a short pause, so a double
  click, a double tap or a held key never merges. rein refuses a merge the branch
  rules block, also for an administrator, and never sends Azure DevOps' policy bypass.
- **Reviews** take their text from the comment box. Requesting changes needs one. On GitLab,
  Bitbucket and Azure DevOps the text is posted as a comment after the verdict.
- **Closing on Bitbucket is final**, so it asks for a second press too.
- **When the answer is lost**, the page says **State unknown** and offers nothing until it has read the pull
  request again, which it also does by itself when the connection is back. You can leave the page while
  something is on its way: it goes on, and cannot be sent twice.

### Work on this PR

**Work on this PR** opens the new-thread draft for the project that is a checkout of the repository.
The thread starts in its own worktree, on a new branch at the commit you saw: `rein/pr-7`, or
`rein/pr-7-2` when that name is taken (the prefix is the one in Settings → Worktrees). No local
branch is reset or reused, even one named like the pull request's. The daemon fetches
`refs/pull/N/head` (GitHub, Gitea, Forgejo), `refs/merge-requests/N/head` (GitLab) or the source
branch (Bitbucket, Azure DevOps) with an explicit refspec, so a clone that fetches only some branches
works. The agent gets your words, then the same context as **Hand PR to agent**, and the pull request
is linked to the thread.

The pull request is saved with the draft, like its text. It is still there after a reload or when you
open that project's draft later, and it goes along to another computer, until you start the thread or
press × beside it. A draft that is already there is never changed: **Work on this PR** puts it in the
[stash](composer.md#prompt-stash) first (unless it is only the prompt this button wrote, or a pull request without words), and a draft you move to a
computer that has one stays where it was. While that draft is starting, the button changes nothing and says so. If rein on the other computer is too old for this, the draft says so and does not start.

The branch does not track the pull request. The agent is told to push to the pull request's own
branch by name; the git button would push the new branch instead.

A pull request from a fork is somebody else's code. Its checkout runs no git hook or filter, checks out no
submodules, downloads no Git LFS files and runs no `rein.json` setup, now or when the worktree is restored
later. The agent starts without the configuration the branch brings, and Antigravity and ACP agents, which
cannot leave it out, do not start there. All of that lasts until you choose **Run setup…** in the thread's
menu ([worktrees.md](worktrees.md#code-from-a-fork)). Bitbucket Cloud and Azure DevOps offer no ref for a
fork's commits, so there a thread cannot start on one.

## Thread links and watching

A thread can hold any number of pull requests from any of its forges. A link is
the account, repository and number; the thread journal stores it in
`daemon_pr_links`, so links survive a daemon restart. The PR's live state is
never part of the link: `ListThreadPullRequests` reads each linked PR from the
forge and returns it with the link, and a failed read is returned as an `error`
with no summary rather than as stale state.

A sidebar row shows the thread's newest link with what the daemon's latest read of it said
(ADR-112): every read above (linking, listing, a watch poll, the auto-settle check) passes the state
and checks to the thread's row, which is republished only when they change. It is labelled as the
last read, never as live; after a restart the chip appears with the next read
([thread-extras.md](thread-extras.md#thread-rows)).

The one exception is how a PR **ended**, which auto-settle needs (ADR-056).
The link row keeps `state`, `merged_at`, `closed_at` and `checked_at`, set only
when a read found the PR merged or closed and cleared when a read finds it
open again. An open PR is never cached as open. A merged PR is final; a closed
one can be reopened, so the auto-settle sweep reads it again before a close
settles a thread. Nothing shown to the person comes from these columns: the
badge and the panel still read the forge.

`ForgePrSummary` carries `merged_at` and `closed_at` for this. GitHub, GitLab
and Gitea/Forgejo report both times. Azure DevOps reports one `closedDate`,
used as the merge time of a completed PR and the close time of an abandoned
one. Bitbucket Cloud reports neither, so a merged or declined PR there falls
back to `updated_on`, its last change. Any forge falls back to the last update
the same way when the time is missing. An open or draft PR has neither time.

A fallback time moves: a comment or a branch deletion after the merge changes
`updated_on`, and a PR that merged before the person's last message could then
look as if it merged after it. So the daemon never caches an end time later
than the read that first saw the PR ended, and while the PR stays merged or
closed a later read never moves the cached time later; it only moves
`checked_at`. A read that finds the PR open clears the row, so a close after a
reopen gets its own time. This applies to every forge, since a forge with real
times never reports one later than the read anyway.

The auto-settle sweep reads a linked PR only for a thread that is a candidate
to settle (not pinned, not set to Never, nothing pending, no watch), however
long it has been idle,
from a background task rather than the sweep itself, at most once every ten
minutes per PR, shared by every thread that links it. A failed read waits ten
minutes, then twenty, doubling up to six hours; a rate limit waits at least
as long as the forge asked, and pauses the sweep's reads of every PR on that
account, not just the one that hit it. A merged PR is never read for this
again. A closed PR is, at the same cadence, even when its close does not
settle the thread (it closed before the link or before your last message),
since it can be reopened and merged.

- `LinkPullRequest` validates the PR with the forge, stores the link and returns
  the current state. `UnlinkPullRequest` removes the link and ends any watch.
- `ListThreadPullRequests` fills the thread header badge and the linked-items
  panel. `ListPrThreads` is the reverse lookup on the Pull requests page.
- `ForgeOpenPr` links the PR it just opened automatically. A draft travels in
  the draft field on GitHub, Bitbucket and Azure DevOps; GitLab and Gitea have no
  such field on their create endpoints, so a draft is a `Draft:` or `WIP:` title
  prefix there, and a title that already carries one is not prefixed twice.
- A PR the agent opens from its own shell is linked too: a command that ran
  `gh pr create`, `glab mr create` or `tea pr create` and printed the PR's URL
  on a line of its own. The host must be known, an account must be able to read
  the PR, and the command must not name that PR itself. The URL counts wherever
  it stands in a long output. A read that fails is tried again after 5 seconds,
  30 seconds and 2 minutes. One command links once, so a link you remove stays
  removed. A subagent's PR is not linked.
- `WatchPullRequest` / `UnwatchPullRequest` start and stop the watch for one
  linked PR.

Watches run in daemon memory and are restored after a restart. While the thread is not settled,
the daemon polls every two minutes and shares one read between every thread
watching the same PR. It wakes the agent by appending a user-visible message
that starts a turn, naming what changed and linking to the PR or comment:

- a check fails;
- the checks pass: every required one or, when the forge names none (no branch
  rules, a token that cannot read them, Bitbucket), every reported one. A
  required check that has not reported yet holds this back. A check that waits
  for someone's approval does not, unless it is required, and is named in the
  message. A pass is reported once per commit; a re-run that passes again is not
  news, a check that joins later is;
- a check or a workflow run waits for someone to approve or start it;
- no check has reported on the newest commit for 15 minutes. Where nothing
  suggests that checks are coming (no required check is named, and none ran
  while the watch did), this is said once per watch rather than after each push;
- the remaining checks finish after a failure was reported;
- someone other than the linked account comments or reviews (including inline
  review comments), or changes the text of such a comment or review;
- the branch starts to conflict, or still does after a push. While the forge
  works mergeability out again, a known conflict stays known;
- the branch is behind its base and the forge refuses to merge it until it is
  rebased or updated. While it also conflicts, only the conflict is reported;
- the merge queue (GitHub) or merge train (GitLab) drops the PR without merging
  it, with the forge's reason;
- the PR merges or closes, which also ends that watch. A PR that is already merged or closed has nothing left to watch, so the panel offers no Watch for it and a watch request ends at once.

Approvals, the outdated branch and the merge queue come from one extra read,
`Forge::watch_signals`, which only the watch makes. Each part can be unknown, and
an unknown part changes nothing: the watcher keeps what it knew. A failure of
this read is not a failed read of the PR; a rate limit still pauses the watch.

| | Approvals | Behind its base | Merge queue removal |
| --- | --- | --- | --- |
| GitHub | runs with `action_required` (a fork's workflow) or `waiting` (a deployment environment, named when `pending_deployments` is readable; one that only waits for its timer is left out) | `mergeable_state` `behind`; when it is `blocked` or `draft`, a rule that wants branches up to date plus `behind_by` | GraphQL `RemovedFromMergeQueueEvent` |
| GitLab | blocking manual jobs | `need_rebase`; behind another blocker, a fast-forward or semi-linear project plus `diverged_commits_count` | the "removed … from the merge train" system note, in the newest 100 notes |
| Gitea, Forgejo, Bitbucket, Azure DevOps | not reported | not reported | not reported |

The first poll reports outstanding approvals and required base updates even
when they predate the watch. Watching again on the same commit does not
repeat them. The 15 minutes
start with the watch's first read of a commit, wait while an approval is
pending, and start over when the daemon restarts.

A change to the visible text counts unless it looks like a small typo fix.
HTML comments, spacing and ticked task boxes do not count. Edits by a `[bot]` account to its own general comment
are a status display and are ignored, except from the two review bots below.

Codex and CodeRabbit messages that only report progress do not wake the agent:
Codex's summary while it is running with no findings, and CodeRabbit's "Review
triggered", "Currently processing" and review-limit notices. They are matched by
the exact markers the bots write, so a message in any other shape is reported.
The result that replaces a notice is compared with what the agent last saw, and
failed pre-merge checks listed under a notice are reported the first time.
Inline comments and reviews are never filtered.

While a turn runs in the thread, or a resume after a usage limit is armed, only
a merge or close is delivered. Other news waits, and arrives as one message about
what has changed by the time the turn ends: a failure that was fixed meanwhile is
never reported. Messages that wait for the person (after a Stop, a restart or an
unclear delivery) do not hold news back: it joins a held queue behind them.

The pull request's title, check names and comments stand in “ ” quotes that they
cannot close, and the message ends by saying that people on the pull request
wrote them, not the user.

When several PRs change together, the agent gets one message per thread
and grant, including its permission ceiling. The first result waits up to
200 ms for the others. Other threads can still get news while one waits.
Stopping a watch, changing its grant or removing its account retires the affected
update, including any private remarks. A push retires old CI results.
A change to the tested merge keeps a failure the forge still reports for
the same attempt. If the queue drops an outdated pass before delivery,
the next read that confirms a pass reports it again. Progress in another
job leaves pending approvals, failures and required-check results in the
queue. A resolved conflict or a rebase no longer required drops out of the
message. Reviews and comments can still reach the agent after a push.

Accepting the message and recording what the watch reported happen together.
A queued merge or close survives a restart even though its watch has ended.
Queued reviews and comments stay in the queue after a merge, a close or the
tenth comment-only message, even if you watch again with the same account and grant.
Editing a queued message makes it yours and keeps it out of this automatic
cleanup.

A merge or close needs only the PR detail. If comments temporarily fail
on an open PR, rein continues checking CI and keeps the last known remarks.
The next complete page is compared with them. With no earlier page it
becomes the first baseline.

When GitHub names no required checks, queued workflows can delay the pass
even before a job appears. A run already represented by a running job
counts once. Concurrent runs count separately until each finishes, even
if a newer run finishes first. Approval waits do not count as builds. If rein
cannot read Actions, it cannot confirm that all advisory checks passed.
Branch rules that name required checks still decide the pass on their own.

The thread badge takes the state of the first successful watch read.
If a watch starts during an outage or a rate limit, a checks read from
the last two minutes can establish that CI was pending on that account
and PR. The first successful poll can then report a failure or the end of
the PR on that same head. Without that evidence old failures stay quiet.

The answer to `watch_pull_request` says how the checks stand at the start,
because that is the baseline and will not be reported: "already passed", which
ones failed, how many run, what awaits approval, whether the branch is behind, or that the PR is already merged and is not watched.

Watching again keeps queued messages under the same account and grant.
The tool's answer covers current checks, conflicts and the PR's state.
A queued failure may also appear in that answer. Comments and reviews
the agent has yet to hear still arrive when its turn ends. Watching again
from the linked-items panel keeps held news too. Only unwatching first
starts from zero. Every watcher keeps its own snapshot and
seen-failure state: a second thread watching the same PR, or a thread watching
again, never replaces another watcher's baseline, so it can neither hide a
change that watcher has not heard nor repeat one it has. A new watch starts
from the current snapshot, and it never clears a rate-limit pause the poller
recorded for that account. While that pause is in effect a watch request spends no
requests: the first poll after the pause takes a new watch's baseline, and tells
a thread that watched before what changed since its last message. A re-watch read
that a poll overtakes is discarded, so a body from before a failure can never move the baseline back and cause the same failure to be
reported twice; a poll read that a re-watch overtakes is discarded too, so a
stale failing body cannot re-report a failure the re-watch already moved past.
Every watcher generation is drawn from one service-wide counter that never
reuses a value, so a read that captured the generation of a watcher the thread
has since unwatched and replaced can never apply its older body to the
replacement. That guard applies to a terminal re-watch as well: when a poll has
changed the watcher meanwhile, the re-watch does not delete it, so a watcher
waiting to retry an undelivered merge wake still gets to deliver it. A
delivered merge, close or tenth-comment wake likewise removes only the watcher
it was computed for: if the thread starts watching again while that message is
being delivered, the new watch stays. A failure wake fires only for a failing
check that was not already failing in that watcher's previous snapshot, so a
re-run that passed and left other checks failing is not reported as a new
failure. A watch ends after ten wakes in a row that brought only comments or
reviews, after eight reads in a row that the forge refused (a rejected token, no
access, no such PR), or when the thread is settled or archived. Refused reads
end it with a message that says why. An outage never ends a watch: while the
forge cannot be reached or answers with a server error, reads are spaced out to
about ten minutes, and the first good one reports what changed. A tenth comment-only wake that cannot be delivered is retried like a
terminal one rather than dropped. A rate limit pauses the account's watches until the
forge's `retry-after` or the reset of an exhausted quota. When GitHub
throttles with quota left, its primary reset does not apply. Without a retry
time rein waits two minutes, doubling up to ten minutes on repeated limits.

The PR, its checks and the extra signals are separate requests that each name
the head commit they saw. When a push lands between them or the target
branch changes, even to another branch at the same commit, the watch
repeats the entire read, up to three attempts. If the commit keeps changing the watch treats
this as an outage and tries again later. It never reports one commit's checks for another.

A failed check read (see "Checks, logs, re-run and commits") is a failed read:
the watcher keeps its baseline, so a partial list can neither wake "the
required checks passed" nor make an old failure look new on the next read. A
read with no reported checks for the same commit keeps the known checks and
failure state, even when the forge layer adds expected rows. A temporary row
for a queued workflow with no jobs disappears if the run is cancelled. Only a
real check report can trigger "the remaining checks finished".

The watch reads the forge through the service's read paths without asking the
30-second checks poller to take on the PR. That poller belongs to the screens
that show a PR; a watch has its own two-minute poll and leaves no entry behind
when the watch or the link goes away.

If rein cannot read saved watches at startup, it tries again at the next
poll or when you change a watch. You can retry without restarting rein.

A wake the daemon cannot deliver (it is shutting down, for example) keeps that
watcher's previous snapshot, and the next poll recomputes the same events and
tries again, also when the thread watched the PR again meanwhile. A snapshot is
stored only while news waits for the thread, so a restart brings that news; every
other watch starts from its first read after the restart. A terminal watch stays
until its wake is delivered. Failed wakes are bounded like refused reads: after
eight in a row the watch ends.

Comments and reviews from the linked account itself never wake the agent. That
needs the account's login, which some credentials do not report (a Bitbucket
workspace or repository access token has no user identity). When the login is
unknown, the watch skips comment and review triggers for as long as it runs
instead of treating every author as someone else, and
`ThreadPullRequest.watch_notice` says so beside the watch state in the
linked-items panel. The other triggers (checks, conflicts, merge and close)
still apply.

Azure DevOps numbers comments within their thread, so rein's id for one is
`<thread>:<comment>` there. A read that fails is never taken for an empty list, on
any forge: the watch would report everything on it as new after the next good read.
Only a first page answered 403 or 404 means that this token has no such list.
What a list or a detail only adds (review and check state of the rows, reviewers,
line counts, linked pull requests) gets 3 seconds; after that the answer goes out
without it.

Because the thread list is a client concern, watch changes do not add a
journaled event. The badge re-reads `ListThreadPullRequests` when its panel
opens and when a wake message is appended to its thread, so a watch that ended
(a merge, a close) stops offering "Stop watching" without waiting for a
reconnect. A reconnect replays the history the client missed. When that replay
includes a user message for this thread — the shape a wake takes — the badge
reads once for the whole burst, so a PR that merged while the client was
offline stops showing "Open" as soon as the client catches up. Replayed
history for another thread costs no forge read. A PR that changes with no wake
at all — for example a PR merged while no thread was watching it — updates when
the panel opens.

## Polling, rate limits and caching

The daemon polls PRs it is watching for checks changes. The base interval is
`REIN_FORGE_POLL_SECS` (default 30, minimum 5); a PR whose reads fail backs off
on its own, up to 300 seconds, while the others keep the base interval. Opening
a PR, its checks or its comments starts (or renews) its watch, and the app that
read it keeps the watch alive while it stays connected (its 20 most recently
read PRs), polled every 5 minutes once 30 minutes passed, so an open PR page
still gets new checks. With no connected reader a watch ends 30 minutes after
the last read once the checks have finished (6 hours at most while they still
run). A watch stops polling once a read finds the PR merged or closed, and ends
with its account (ADR-123). A state change broadcasts a transient `forge_checks_updated` event
carrying the PR, aggregated state, counts and the connection's current durable
`last_seq`. The event is not journaled, so a client that reconnects re-fetches.
The PR page treats a pushed event as the freshest snapshot: it bumps a
generation counter, and a checks request that was already in flight keeps an
older generation, so its late answer (or failure) does not replace the pushed
one.

Each account gets a client with a local request budget,
`REIN_FORGE_RPM` (default 120 requests/minute). Every response is also checked
against the forge's own limits:

- Each rate-limit window is tracked on its own, named by
  `x-ratelimit-resource`: GitHub's REST (`core`), GraphQL and search (30 a
  minute) windows never stop or reopen each other. A request's window is
  chosen from its endpoint relative to the API root, so a repository named
  `search` stays in `core`. Other forges have one window. A `Retry-After` holds
  the window the request was sent on as well as the one the reply names. Replies can arrive out of order, so a late reply from the same
  window (same `x-ratelimit-reset`) never raises what is left; the real reset
  is stored, up to an hour.
- Background reads (the scheduled PR watch poll, the checks poller, the
  auto-settle sweep) stop
  while a tenth of a window, or of the local budget, is left, and never sleep
  waiting for a reset: they fail at once and back off, so a person's own click
  is never queued behind them. Once a window drops below that reserve it stays
  closed to background reads until its reset. Interactive requests spend a
  window down to zero; that includes linking a PR, listing a thread's PRs, an
  agent tool's read and a watch's first read.
- `retry-after` on a 429 is honoured and surfaced as
  `ForgeError::RateLimited { retry_after_secs, retry_at }`; the daemon does not
  spin. A 403 is a rate limit only when `x-ratelimit-remaining` is `0` or the
  body names a limit (GitHub's secondary and abuse limits): an enterprise
  proxy's 403 with only a `Retry-After` is a refusal and pauses nothing. A
  watch paused by a primary limit resumes at its reset time.
- GitHub responses with an `etag` (bodies up to 1 MiB) are cached in memory and
  revalidated with `if-none-match`; a `304` serves the cached body and GitHub
  does not count it against the quota. List reads (comments, reviews, commits,
  rulesets) are revalidated too: the cached page keeps its own `Link` header,
  so a `304` page one still leads to page two. A background read reuses a body
  the forge confirmed in the last 10 seconds without asking again, so one
  watch poll reads the PR and its reviews once. A cached body is dated by when
  its request was sent, and a write ends that reuse when it starts and again
  when it ends, so a read that overlapped a write is never reused as fresh.
- A branch without classic protection (`404`, or `403` without admin access)
  is remembered for 10 minutes instead of being asked on every checks poll.
- Pagination follows `link: rel="next"` when present and otherwise the
  page/`limit` contract, with a hard cap so a misbehaving server cannot loop.
  Gitea and Forgejo may serve fewer rows than `limit=50` asks for, so whether
  another page exists comes from their `Link` and `x-total-count` headers; a
  later page that fails is an error, never a shorter list.
- Response bodies are capped at 32 MiB. Bitbucket and Gitea serve a PR's diff
  as one patch: it is parsed once per head and base commit and later Code-tab
  pages are slices of it; a patch over the cap is listed file by file (the
  diffstat or `/files`), without its lines, and later pages of the same
  commits skip the download. Gitea commits and comments say the list was cut
  from the server's own headers, not from a row count.

The account's token only goes to the forge's own web and API origins. A `Link`
next page on another host is an error, not a request, and a redirect is
followed only while it stays on the same origin: reqwest strips
`Authorization` on a cross-host redirect but not GitLab's `PRIVATE-TOKEN`, so a
moved or misconfigured instance's redirect stops with "redirected to another
host" instead.

Opening a pull request is idempotent. If the create request times out after
the forge made the PR, or is refused because one already exists, the daemon
looks up the PR for the same head branch inside the remaining budget (part of
the budget is kept for this) and returns it only when it is open or a draft,
targets the same base, and its head is the commit just pushed; the detail read
is checked again. GitLab, Bitbucket and Gitea list PRs from any fork by branch
name, so the head commit is what keeps a fork's same-named branch from being
taken. A PR into another base, a closed one, or one whose head differs is
never reused.

Error messages redact the account's own configured credential first, verbatim
and in every form an error body or URL can echo it: quoted inside a JSON
message, percent-encoded (the `%xx` escapes match whichever hex case the server
used), or Base64 inside a Basic header. Every copy in a body is replaced, so a
message that carries the plain value plus an uppercase- and a lowercase-escaped
copy loses all three. A JSON body is redacted as decoded strings and object
keys before a nested value is serialized into the message, so a credential
containing a quote cannot come back as a JSON-escaped `\"` value and a
credential used as a key cannot come back as a property name; the escaped
spelling is also matched as a second layer. A JSON body with no known message
key is serialized from the redacted decoded value, never from the raw body, so
a `\/` or `\u00xx` spelling does not survive. Matching normalizes the text once
and replaces every match offset in a single pass, so a body that echoes the
credential thousands of times stays linear. A pattern-based pass removes
anything that still looks like a GitHub, GitLab or Atlassian token. The
redacted message is what reaches a log or a protocol error; the raw response
body never does.

## Testing

`crates/rein-forge/tests/checks_and_commits.rs` replays fixtures from
`tests/fixtures/`. The Gitea commit list was recorded from Gitea 1.22
(`REIN_RECORD_FIXTURES=<dir> ./scripts/test-forges.sh` re-records); the GitHub and
GitLab ones follow those providers' REST schemas. `./scripts/test-forges.sh --ui`
also checks the Commits tab and the disabled re-run reason against Docker Gitea.

The client tests are wiremock tests with realistic JSON for each API shape:
GitHub REST + GraphQL, ETag/304, 429 `retry-after`; GitLab MR, changes, diffs,
discussions and jobs; Gitea/Forgejo PRs, raw diff, comments, reviews, statuses;
Bitbucket Cloud PRs, diffstat (including the paging cap), the `/diff`
redirect, comment `parent` chains, build statuses, basic/bearer auth,
repository-token validation with both account endpoints rejecting, the
documented `q=` filters (including uuid-based personal filters for a viewer
without a nickname and a namesake account) and duplicate-free pages, an opaque
`next` cursor on the second PR page, a distant page served by the documented
`page` parameter, comments `has_more` at the page cap, file-level comments and
`inline.outdated` threads,
`ssh.bitbucket.org`, and same-origin `next` handling; GitLab overflow,
`collapsed` and `too_large` changes and content lines that begin `+++`/`---`;
Azure DevOps PRs, raw
iteration arrays, changed-file contents, the 100-file per-page budget, threads,
statuses across iterations, same-name policy evaluations, missing versus empty
`value` collections, a failed policy read, PRs without `_links`, unknown line
counts, fork PRs whose source side exists only in the fork, unexpected item
404s, `undelete` change types, PAT auth, commit `continuationToken` pages and
per-page diff contents. They also cover the
remote-URL parsing matrix (including percent-decoded segments and the legacy
`vs-ssh.visualstudio.com` host), diff parsing and pagination, the local
unified-diff builder, and the agent-context renderer.

Two live tests are ignored by default:

```sh
# Real GitHub read-only test (needs a token; no writes).
REIN_GITHUB_TOKEN=... cargo test -p rein-forge --test wiremock_clients \
  -- --ignored live_github_read_only

# Real Gitea/Forgejo, started and torn down by the script.
./scripts/test-forges.sh            # Gitea
./scripts/test-forges.sh --forgejo  # Forgejo
./scripts/test-forges.sh --github   # also run the read-only GitHub test
```

`scripts/test-forges.sh` starts the forge on a free published port, creates an
admin and token through the forge's CLI, seeds a private repository, a feature
branch, a PR, a commit status and a comment through the HTTP API, runs
list/detail/diff/comments/comment/reply/checks, and removes the container on
exit (including failure). It uses the Docker CLI, falling back to `docker.exe`
under WSL.

GitLab has no live Docker test yet: its wiremock coverage is complete, and a
live run needs a token and a project. Set `REIN_GITLAB_TOKEN` and a repository
if you add one.
