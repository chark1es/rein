import { ISSUES, mountLegal, type Section } from "./Legal";

const sections: Section[] = [
  {
    id: "scope",
    title: "Who this covers",
    body: (
      <>
        <p>
          This policy covers three things run by the rein maintainers (“we”): the hosted relay,
          rein-connect, at <code>rein.spwnd.dev</code> (also reachable as{" "}
          <code>rein-connect.spwnd.dev</code> and the older <code>h4rn.spwnd.dev</code>); this
          website; and the rein apps for desktop, phone and browser as we publish them.
        </p>
        <p>
          rein is software you run on your own machines. The daemon, your threads, your code and
          your credentials live there, under your control, and we never receive them. If you use a
          relay someone else runs, or run your own, that operator is responsible for it and this
          policy does not apply to it.
        </p>
      </>
    ),
  },
  {
    id: "local",
    title: "What stays on your machines",
    body: (
      <>
        <p>
          The rein daemon stores your threads, prompts, agent replies, tool output, diffs, terminal
          sessions, attachments, settings and credentials on the machine it runs on. Your desktop,
          phone and browser talk to it over a <strong>Noise end-to-end encrypted session</strong>{" "}
          whose keys are exchanged when you pair a device. When that session passes through the
          relay, the relay forwards encrypted frames it cannot read, padded so that their sizes are
          only approximate.
        </p>
        <p>
          API keys, harness logins and MCP server secrets stay on the host that uses them. Other
          devices are told that a credential exists, never its value.
        </p>
      </>
    ),
  },
  {
    id: "relay",
    title: "What the hosted relay keeps",
    body: (
      <>
        <p>
          You only need the relay to reach your machines from outside your network or tailnet, to
          sign in across devices, and to get phone alerts. When you sign in to it, it stores the
          following in its database.
        </p>
        <table className="s-legal-table">
          <thead>
            <tr>
              <th scope="col">Data</th>
              <th scope="col">Why</th>
            </tr>
          </thead>
          <tbody>
            <tr>
              <td>
                Your email address, display name and avatar URL, and the ID your sign-in provider
                gives you
              </td>
              <td>To know who you are and show it in the apps.</td>
            </tr>
            <tr>
              <td>Your sign-in provider's refresh token, encrypted</td>
              <td>To keep you signed in. It is deleted and revoked when you sign out.</td>
            </tr>
            <tr>
              <td>
                Devices and machines: names, kind (desktop, phone, browser, daemon), platform,
                public keys, pairing scopes, and when each was last seen
              </td>
              <td>To pair devices, show presence, and let you revoke a device.</td>
            </tr>
            <tr>
              <td>Host names, including WSL distro names, and whether each is enabled</td>
              <td>To list your machines in every app.</td>
            </tr>
            <tr>
              <td>
                The network addresses your daemon advertises: its LAN and Tailscale address and port
              </td>
              <td>So your devices can try a direct path before using the relay.</td>
            </tr>
            <tr>
              <td>
                Sessions: an IP address and browser or app user agent, recorded when a sign-in is
                refreshed
              </td>
              <td>Security: to spot sign-ins you don't recognise.</td>
            </tr>
            <tr>
              <td>
                An audit log of sign-ins, sign-outs, device changes, pairings and relay connections,
                plus remote actions your daemon reports, such as a thread created in a workspace, a
                file written (with its path), or a terminal opened
              </td>
              <td>Security and troubleshooting.</td>
            </tr>
            <tr>
              <td>
                Usage records, sent every 30 seconds while a daemon is signed in: token counts, cost
                estimates, model, harness, provider, account label, timings, thread and run IDs, and
                the workspace path
              </td>
              <td>To show usage across all your machines.</td>
            </tr>
            <tr>
              <td>
                Account-limit snapshots: account labels, hashed account identities and allowance
                windows, never keys
              </td>
              <td>To show how much is left on each account. Kept for 24 hours.</td>
            </tr>
            <tr>
              <td>
                Skills you choose to sync: their names, descriptions and versions, and their
                contents, encrypted at rest with the relay's own key
              </td>
              <td>
                To copy skills between your machines. Sync only runs when you press Sync. Because
                the relay holds the key, its operator could decrypt synced skills; the daemon
                refuses to upload a skill that contains a detected secret.
              </td>
            </tr>
            <tr>
              <td>
                Phone alert registrations: the push token, app ID, app version and platform, plus
                the last alert state per thread
              </td>
              <td>To deliver alerts once and not repeat them.</td>
            </tr>
          </tbody>
        </table>
        <p>
          The relay also sees connection metadata: which device is connected to which machine, when,
          for how long, and roughly how much data moves.
        </p>
        <h3>Phone alerts</h3>
        <p>
          Alerts are off until you turn them on, both on the host and on the phone. When they are
          on, an alert carries the thread's <strong>title</strong> (up to 120 characters, usually
          the first line of your first message) and the <strong>project name</strong>, plus the
          state (for example “Finished” or “Needs approval”). It passes through the relay in plain
          text to Google Firebase Cloud Messaging (Android) or the Apple Push Notification service
          (iPhone), which deliver it to your phone. Alerts never include message text, tool output,
          code, diffs, file paths or credentials.
        </p>
        <h3>Guest links</h3>
        <p>
          Guest links are an experimental feature, off by default. A guest link's page and its data
          (the thread's history and replies) pass through the relay as ordinary HTTPS rather than
          inside an end-to-end encrypted session. The relay holds each exchange in memory only and
          does not store or log it.
        </p>
      </>
    ),
  },
  {
    id: "logs",
    title: "Server logs",
    body: (
      <p>
        The relay's logs record the request method, the route (with tokens removed), status and
        timing. They do not record IP addresses, email addresses or request bodies. IP addresses are
        held in memory briefly for rate limiting. We use logs only to run and debug the service.
      </p>
    ),
  },
  {
    id: "website",
    title: "This website",
    body: (
      <>
        <p>
          This site has no analytics, advertising, tracking pixels or cookies. Your theme choice is
          kept in your browser's local storage. To show the current version and download links, your
          browser asks GitHub's public API for the latest release, so GitHub sees that request.
          Downloads are served by GitHub. Our hosting provider may keep standard access logs (IP
          address, time and page) for security.
        </p>
        <p>
          The live demo is the real rein app running entirely in your browser on made-up data. It
          connects to nothing, and anything it saves stays in your browser's local storage.
        </p>
      </>
    ),
  },
  {
    id: "apps",
    title: "The apps",
    body: (
      <>
        <p>
          The rein apps contain no analytics, advertising or crash-reporting SDKs. They make these
          outside connections:
        </p>
        <ul>
          <li>
            The desktop app checks GitHub for updates every few hours. You can turn this off in
            Settings.
          </li>
          <li>
            The daemon asks the npm registry which harness versions are current, and, using the
            credentials already on your machine, asks Anthropic, OpenAI, OpenCode and Google how
            much of each account's allowance is left. Those requests go straight from your machine
            to those services, not through us.
          </li>
          <li>
            Forge features talk to GitHub or the GitLab host you configure, with your own sign-in.
          </li>
          <li>
            The Android app uses Firebase Cloud Messaging only to receive alerts. The iPhone app
            uses the Apple Push Notification service.
          </li>
        </ul>
        <p>
          The coding agents rein runs (Claude Code, Codex, OpenCode, Antigravity and others) send
          your prompts and code to their own providers under your own accounts. Those providers'
          policies cover that data; rein doesn't add to it.
        </p>
      </>
    ),
  },
  {
    id: "sharing",
    title: "Who we share data with",
    body: (
      <>
        <p>
          We don't sell personal data or share it for advertising. Data reaches others only as
          follows:
        </p>
        <ul>
          <li>The sign-in provider you choose, which has its own privacy policy.</li>
          <li>Google and Apple, for phone alerts you turn on, as described above.</li>
          <li>
            The companies that host the relay and this website, which process data on our behalf.
          </li>
          <li>Anyone we are required to disclose to by law, and only what is required.</li>
        </ul>
      </>
    ),
  },
  {
    id: "retention",
    title: "How long we keep it",
    body: (
      <>
        <ul>
          <li>Account-limit snapshots: 24 hours.</li>
          <li>Sign-in sessions: they expire after 30 days unless refreshed.</li>
          <li>
            Revoked devices: their pairings and push tokens are deleted at once. A record that the
            device existed and was revoked remains.
          </li>
          <li>
            Everything else, including usage records and the audit log, is kept while your account
            exists. We don't yet delete these automatically on a schedule.
          </li>
        </ul>
        <p>
          When we delete an account, its rows are removed from the relay's database. Audit entries
          are kept for security with your account reference removed.
        </p>
      </>
    ),
  },
  {
    id: "choices",
    title: "Your choices and rights",
    body: (
      <>
        <ul>
          <li>Use rein without the relay at all, on a LAN or a tailnet, or run your own relay.</li>
          <li>Leave phone alerts, guest links and skill sync off.</li>
          <li>Revoke any device from Settings, and sign out to delete the stored sign-in token.</li>
          <li>
            Ask us for a copy of your data, a correction, or deletion of your account. There is no
            self-service delete button yet, so we handle these requests by hand.
          </li>
        </ul>
        <p>
          Depending on where you live, you may have further rights, such as to object to or restrict
          processing or to complain to a data protection authority. We process relay data because it
          is needed to provide the service you signed up for, and logs and audit records for our
          legitimate interest in keeping it secure.
        </p>
      </>
    ),
  },
  {
    id: "security",
    title: "Security",
    body: (
      <p>
        Sessions between your devices and your machines are end-to-end encrypted. Stored sign-in
        tokens and synced skills are encrypted at rest, and the relay keeps only hashes of pairing
        secrets. No system is perfectly secure. If you find a vulnerability, please tell us
        privately as described under Contact rather than in a public issue.
      </p>
    ),
  },
  {
    id: "children",
    title: "Children",
    body: (
      <p>
        rein is a tool for software developers and is not directed at children. We don't knowingly
        collect data from anyone under 16. If you think we have, contact us and we will delete it.
      </p>
    ),
  },
  {
    id: "changes",
    title: "Changes",
    body: (
      <p>
        We will update this page when what we collect changes, and change the date at the top. For
        significant changes we will also note them in the release notes.
      </p>
    ),
  },
  {
    id: "contact",
    title: "Contact",
    body: (
      <p>
        For privacy questions and data requests, open an issue at{" "}
        <a href={ISSUES}>github.com/chark1es/rein/issues</a> and ask for a private follow-up. Don't
        put personal data or vulnerability details in a public issue; say what it is about and we
        will reply with a private way to continue.
      </p>
    ),
  },
];

mountLegal({
  title: "Privacy policy",
  summary: (
    <>
      <h2>The short version</h2>
      <ul>
        <li>Your code, prompts, transcripts and credentials stay on your machines.</li>
        <li>The hosted relay forwards end-to-end encrypted traffic it cannot read.</li>
        <li>
          It does keep account, device, usage and audit records, listed below, and phone alerts you
          turn on carry a thread title and project name.
        </li>
        <li>No analytics, ads or tracking, in the apps or on this site.</li>
      </ul>
    </>
  ),
  sections,
});
