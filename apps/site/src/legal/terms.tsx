import { CONTACT, mountLegal, type Section, SectionList } from "./Legal";

const sections: Section[] = [
  {
    id: "agreement",
    title: "What these terms cover",
    body: (
      <>
        <p>
          These terms apply when you use the hosted relay, rein-connect, at{" "}
          <code>rein.spwnd.dev</code> (the “service”), this website, and the rein apps as published
          by the developer who runs rein (“we”), the owner of the chark1es/rein project. By signing
          in to the service or using the apps, you agree to them. If you don't agree, don't use the
          service.
        </p>
        <p>
          You must be old enough to form a binding agreement where you live, and at least 13 (or 16
          where your local law sets a higher age). If you use rein for an organisation, you confirm
          you may accept these terms for it.
        </p>
      </>
    ),
  },
  {
    id: "license",
    title: "The software",
    body: (
      <p>
        rein's source code is released under the MIT License, which governs your use, copying,
        modification and distribution of the code. Nothing in these terms limits the rights that
        license gives you. These terms add rules only for the service we operate.
      </p>
    ),
  },
  {
    id: "service",
    title: "The hosted relay",
    body: (
      <>
        <p>
          The service is provided free of charge so the apps work without setup. It lets your
          devices sign in, pair with your machines, reach them from outside your network, and
          receive phone alerts. You can use rein without it, or run your own relay.
        </p>
        <p>
          We may change, limit or stop the service at any time, including setting usage limits. We
          will try to give notice of significant changes in the release notes, but we don't promise
          any level of availability.
        </p>
      </>
    ),
  },
  {
    id: "account",
    title: "Your account and devices",
    body: (
      <ul>
        <li>Keep your sign-in and your paired devices secure. Revoke any device you lose.</li>
        <li>You are responsible for what happens through your account and devices.</li>
        <li>Tell us promptly if you think your account has been misused.</li>
      </ul>
    ),
  },
  {
    id: "agents",
    title: "Agents act on your machines",
    body: (
      <>
        <p>
          rein starts and supervises coding agents on machines you control. Those agents can read
          and change files, run commands and reach the network, within the permissions you give them
          and the approvals you grant. You decide what to approve, and you are responsible for what
          the agents you run do and for reviewing their output before you rely on it.
        </p>
        <p>
          Agents and their providers (for example Anthropic, OpenAI, OpenCode or Google) are third
          parties. Your use of them is governed by your agreements with those providers, including
          their usage limits and acceptable use rules.
        </p>
      </>
    ),
  },
  {
    id: "use",
    title: "Acceptable use",
    body: (
      <>
        <p>Don't use the service to:</p>
        <ul>
          <li>break the law or infringe anyone's rights;</li>
          <li>access machines, accounts or data you aren't authorised to access;</li>
          <li>
            probe, attack, overload or disrupt the service, or get around its limits or security;
          </li>
          <li>
            relay traffic unrelated to supervising your own agents, or resell or share access to the
            service;
          </li>
          <li>distribute malware or send spam through guest links or any other feature.</li>
        </ul>
        <p>
          We may suspend or close accounts that break these rules or put the service or other users
          at risk. Where we reasonably can, we will tell you why.
        </p>
      </>
    ),
  },
  {
    id: "content",
    title: "Your content",
    body: (
      <p>
        Your code, prompts and agent output are yours. Most of it never reaches us, because sessions
        are end-to-end encrypted between your devices and machines. For the limited data the service
        does store, such as skills you sync and the titles in phone alerts, you give us permission
        to store, process and transmit it only as needed to run the service for you. The{" "}
        <a href="/privacy/">privacy policy</a> lists what that data is.
      </p>
    ),
  },
  {
    id: "warranty",
    title: "No warranty",
    body: (
      <p>
        The service, the website and the apps are provided{" "}
        <strong>“as is” and “as available”</strong>, without warranties of any kind, express or
        implied, including fitness for a particular purpose, non-infringement, and that they will be
        uninterrupted, secure or error-free. Agents can make mistakes, and rein may fail to surface
        a request, an alert or a state change.
      </p>
    ),
  },
  {
    id: "liability",
    title: "Limitation of liability",
    body: (
      <p>
        To the extent the law allows, we are not liable for any indirect, incidental, special,
        consequential or punitive damages, or for lost data, profits, or time, arising from your use
        of the service, the website or the apps, including from actions taken by agents you run. Our
        total liability for any claim about the service is limited to the amount you paid us for it
        in the twelve months before the claim, which for the free service is zero. Some places don't
        allow these limits, so they may not fully apply to you.
      </p>
    ),
  },
  {
    id: "ending",
    title: "Ending",
    body: (
      <p>
        You can stop using the service at any time, and delete your account from Settings → Account
        &amp; relay → Delete account, as the <a href="/privacy/">privacy policy</a> describes. We
        may end your access as described above. The sections on the software license, your content,
        no warranty and limitation of liability continue after that.
      </p>
    ),
  },
  {
    id: "changes",
    title: "Changes to these terms",
    body: (
      <p>
        We may update these terms. When we do, we change the date at the top, and for significant
        changes we note them in the release notes. If you keep using the service after a change
        takes effect, you accept the new terms.
      </p>
    ),
  },
  {
    id: "contact",
    title: "Contact",
    body: (
      <p>
        Questions about these terms go to <a href={`mailto:${CONTACT}`}>{CONTACT}</a>.
      </p>
    ),
  },
];

mountLegal({
  date: "Effective: 5 December 2026",
  toc: sections,
  title: "Terms of use",
  summary: (
    <>
      <h2>The short version</h2>
      <ul>
        <li>The code is MIT licensed. These terms only add rules for the relay we host.</li>
        <li>The hosted relay is free and provided as is, with no uptime promise.</li>
        <li>The agents you run act on your machines; what you approve is up to you.</li>
        <li>Don't abuse the relay or use it to reach things you aren't allowed to.</li>
      </ul>
    </>
  ),
  children: <SectionList sections={sections} />,
});
