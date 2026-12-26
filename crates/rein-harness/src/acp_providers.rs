//! The agents rein knows by name.
//!
//! Each runs through [`crate::GenericAcpHarness`] like any configured command.
//! Pi is the one without an ACP server: its command is its own RPC mode, which
//! `crate::pi_rpc` speaks.
//! What a definition adds is the vendor's own launch line and where that agent
//! keeps its permission level, because none of them uses the ids rein's shared
//! table reads. `docs/provider-catalog.md` records the source of each fact.
//!
//! A configured agent is matched by what it runs, not by a stored label, so a
//! command someone typed before the catalog existed gets the same treatment,
//! and editing the command to something else stops it.

use rein_protocol::{AcpAgentSpec, AcpWorkingDir, ProviderLimitation, RuntimeMode};

use crate::acp::AcpPermissions;
use crate::setup::Platform;

/// The folder in the daemon's data directory that registry installs live in.
/// The next path component is the registry id.
pub const REGISTRY_DIR: &str = "acp-registry";

/// The id of the provider that runs over Pi's own RPC mode.
pub(crate) const PI: &str = "pi";
const PI_RPC_MODE: [&str; 2] = ["--mode", "rpc"];
const PI_PACKAGE_FOLDER: &str = "/@earendil-works/pi-coding-agent/";

/// One agent rein knows by name.
#[derive(Debug)]
pub struct AcpProvider {
    /// Stable id, also the suggested instance id.
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    /// The executable's name.
    pub command: &'static str,
    /// The arguments that start its ACP server, or Pi's RPC mode.
    pub args: &'static [&'static str],
    /// Variables it is started with, under the person's own.
    pub env: &'static [(&'static str, &'static str)],
    /// Another program it cannot run without.
    pub requires: Option<&'static str>,
    /// Its id in the ACP registry.
    pub registry_id: Option<&'static str>,
    /// The npm package that carries it, for a command that runs it with `npx`.
    package: Option<&'static str>,
    /// The vendor's install commands for macOS and Linux, and for Windows.
    install: (Option<&'static str>, Option<&'static str>),
    /// The command that signs in.
    pub sign_in: &'static str,
    /// The page the launch line comes from.
    pub docs_url: &'static str,
    /// Permission levels it can run in.
    pub modes: &'static [RuntimeMode],
    /// What rein cannot do with it.
    pub limitations: &'static [ProviderLimitation],
    permissions: AcpPermissions,
}

/// Every provider, in the order Settings shows them.
pub static ACP_PROVIDERS: &[AcpProvider] = &[
    AcpProvider {
        id: "copilot",
        name: "GitHub Copilot",
        command: "copilot",
        args: &["--acp"],
        env: &[],
        requires: None,
        registry_id: Some("github-copilot-cli"),
        package: Some("@github/copilot"),
        install: (
            Some("npm install -g @github/copilot"),
            Some("npm install -g @github/copilot"),
        ),
        sign_in: "copilot login",
        docs_url: "https://docs.github.com/en/copilot/reference/copilot-cli-reference/acp-server",
        modes: &[RuntimeMode::ApprovalRequired, RuntimeMode::FullAccess],
        limitations: &[ProviderLimitation::PreviewProtocol],
        // `allow_all` also has `auto`, a model's review that GitHub calls "not
        // a security boundary". It is none of rein's levels.
        permissions: AcpPermissions::Option {
            id: "allow_all",
            values: &[
                ("off", RuntimeMode::ApprovalRequired),
                ("on", RuntimeMode::FullAccess),
            ],
        },
    },
    AcpProvider {
        id: "cursor",
        name: "Cursor",
        command: "cursor-agent",
        args: &["acp"],
        env: &[],
        requires: None,
        registry_id: Some("cursor"),
        package: None,
        install: (None, None),
        sign_in: "cursor-agent login",
        docs_url: "https://cursor.com/docs/cli/acp",
        modes: &[RuntimeMode::Plan, RuntimeMode::FullAccess],
        limitations: &[ProviderLimitation::ApprovalsUnconfirmed],
        // `agent` edits files without a permission request in some versions,
        // so it is never shown as Approval required. `ask` answers questions
        // and changes nothing; it is not rein's "ask first" level.
        permissions: AcpPermissions::Modes(&[
            ("agent", RuntimeMode::FullAccess),
            ("plan", RuntimeMode::Plan),
        ]),
    },
    AcpProvider {
        id: "kiro",
        name: "Kiro",
        command: "kiro-cli",
        // The V2 engine has no supervised level over ACP. `cli` keeps the
        // sign-in's tokens inside Kiro.
        args: &["acp", "--agent-engine=v3", "--auth-method=cli"],
        env: &[],
        requires: None,
        registry_id: Some("kiro"),
        package: None,
        install: (
            Some("curl -fsSL https://cli.kiro.dev/install | bash"),
            Some("irm 'https://cli.kiro.dev/install.ps1' | iex"),
        ),
        sign_in: "kiro-cli login",
        docs_url: "https://kiro.dev/docs/cli/acp/",
        modes: &[RuntimeMode::ApprovalRequired, RuntimeMode::FullAccess],
        limitations: &[ProviderLimitation::PersonasChosenInAgent],
        // Kiro's modes are personas. A session starts with autopilot on.
        permissions: AcpPermissions::Option {
            id: "autopilot",
            values: &[
                ("off", RuntimeMode::ApprovalRequired),
                ("on", RuntimeMode::FullAccess),
            ],
        },
    },
    AcpProvider {
        id: PI,
        name: "Pi",
        command: "pi",
        args: &["--mode", "rpc"],
        env: &[],
        requires: None,
        // The registry lists the community bridge, not Pi: see [`PI_ACP`].
        registry_id: None,
        package: None,
        install: (
            Some("curl -fsSL https://pi.dev/install.sh | sh"),
            Some("irm https://pi.dev/install.ps1 | iex"),
        ),
        sign_in: "pi auth login <provider>",
        docs_url: "https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/rpc.md",
        modes: &[RuntimeMode::FullAccess],
        limitations: &[ProviderLimitation::NoApprovals],
        permissions: AcpPermissions::Always(RuntimeMode::FullAccess),
    },
    AcpProvider {
        id: "muse",
        name: "Muse Code",
        command: "muse",
        args: &["acp"],
        env: &[
            ("MUSE_EXPERIMENTAL_ACP", "on"),
            // Muse's own model otherwise answers the permission requests.
            ("MUSE_DISABLE_APPROVAL_JUDGE", "1"),
        ],
        requires: None,
        registry_id: Some("muse-code"),
        package: None,
        install: (
            Some("curl -fsSL https://dev.meta.ai/install.sh | bash"),
            Some("irm https://dev.meta.ai/install.ps1 | iex"),
        ),
        sign_in: "muse login",
        docs_url: "https://dev.meta.ai/docs/muse-code",
        modes: &[RuntimeMode::ApprovalRequired, RuntimeMode::FullAccess],
        limitations: &[
            ProviderLimitation::PreviewProtocol,
            ProviderLimitation::SandboxStaysOn,
        ],
        // `onRequest` lets the model decide what to ask about, and
        // `denyUnmatched` refuses instead of asking.
        permissions: AcpPermissions::Modes(&[
            ("promptUnmatched", RuntimeMode::ApprovalRequired),
            ("allowAll", RuntimeMode::FullAccess),
        ]),
    },
    AcpProvider {
        id: "fx",
        name: "fx",
        command: "fx",
        args: &["acp"],
        env: &[],
        requires: None,
        registry_id: None,
        package: None,
        install: (Some("curl -fsSL https://fx.sh/setup.sh | bash"), None),
        sign_in: "fx login",
        docs_url: "https://fx.sh/docs/using-fx/acp",
        modes: &[RuntimeMode::ApprovalRequired, RuntimeMode::FullAccess],
        limitations: &[
            ProviderLimitation::PermissionAtStart,
            ProviderLimitation::NoWindows,
        ],
        // A mode set in the session is saved as the person's own default for
        // every later fx run; the flag applies to this process only.
        permissions: AcpPermissions::Launch {
            flag: "--permission-mode",
            values: &[
                ("ask", RuntimeMode::ApprovalRequired),
                ("full-access", RuntimeMode::FullAccess),
            ],
        },
    },
];

/// The community ACP bridge over Pi. The catalog offers Pi itself, but a
/// bridge someone configured or installed from the registry keeps working, and
/// needs its permission level read the right way.
pub static PI_ACP: AcpProvider = AcpProvider {
    id: "pi-acp",
    name: "Pi (pi-acp)",
    command: "pi-acp",
    args: &[],
    env: &[],
    requires: Some("pi"),
    registry_id: Some("pi-acp"),
    package: Some("pi-acp"),
    install: (
        Some("npm install -g @earendil-works/pi-coding-agent pi-acp"),
        Some("npm install -g @earendil-works/pi-coding-agent pi-acp"),
    ),
    sign_in: "pi-acp --terminal-login",
    docs_url: "https://github.com/svkozak/pi-acp",
    modes: &[RuntimeMode::FullAccess],
    limitations: &[
        ProviderLimitation::CommunityAdapter,
        ProviderLimitation::NoApprovals,
    ],
    // What the adapter lists as modes are thinking levels.
    permissions: AcpPermissions::Always(RuntimeMode::FullAccess),
};

/// Everything a configured agent can turn out to be.
fn known() -> impl Iterator<Item = &'static AcpProvider> {
    ACP_PROVIDERS.iter().chain(std::iter::once(&PI_ACP))
}

impl AcpProvider {
    /// The configuration that runs this provider from `PATH`.
    pub fn agent(&self) -> AcpAgentSpec {
        AcpAgentSpec {
            id: self.id.to_owned(),
            name: self.name.to_owned(),
            command: self.command.to_owned(),
            args: self.args.iter().map(|arg| (*arg).to_owned()).collect(),
            env: self
                .env
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            working_dir: AcpWorkingDir::ThreadWorkspace,
        }
    }

    /// The vendor's install command for `platform`.
    pub fn install_command(&self, platform: Platform) -> Option<&'static str> {
        match platform {
            Platform::Posix => self.install.0,
            Platform::Windows => self.install.1,
        }
    }
}

/// The provider with this ACP registry id.
pub fn provider_for_registry(registry_id: &str) -> Option<&'static AcpProvider> {
    known().find(|provider| provider.registry_id == Some(registry_id))
}

/// The provider a configured agent runs, when it is one rein knows.
pub fn provider_for(agent: &AcpAgentSpec) -> Option<&'static AcpProvider> {
    if let Some(id) = registry_install_of(agent) {
        return provider_for_registry(id);
    }
    // Only the RPC mode makes a command Pi: the name is short enough for
    // another program to have it, and Pi's other modes are not for a client.
    let rpc = agent.args.windows(2).any(|pair| pair == PI_RPC_MODE);
    let program = file_stem(&agent.command);
    if let Some(provider) = known().find(|provider| {
        program.eq_ignore_ascii_case(provider.command) && (provider.id != PI || rpc)
    }) {
        return Some(provider);
    }
    // `node …/@earendil-works/pi-coding-agent/dist/bundle/cli.js`, the way
    // past npm's `pi.cmd` on Windows.
    if rpc
        && agent
            .args
            .iter()
            .any(|arg| arg.replace('\\', "/").contains(PI_PACKAGE_FOLDER))
    {
        return known().find(|provider| provider.id == PI);
    }
    // `npx -y pi-acp@1.2.3`, and the same through another package runner.
    known().find(|provider| {
        provider.package.is_some_and(|package| {
            agent.args.iter().any(|arg| {
                arg.strip_prefix(package)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('@'))
            })
        })
    })
}

/// The registry id a configured agent was installed from: the folder after
/// [`REGISTRY_DIR`] in its command, or in the script a runtime starts.
pub fn registry_install_of(agent: &AcpAgentSpec) -> Option<&str> {
    install_path_parts(agent).map(|(id, _)| id)
}

/// The version folder of that install.
pub fn registry_version_dir_of(agent: &AcpAgentSpec) -> Option<&str> {
    install_path_parts(agent).map(|(_, version)| version)
}

fn install_path_parts(agent: &AcpAgentSpec) -> Option<(&str, &str)> {
    std::iter::once(agent.command.as_str())
        .chain(agent.args.first().map(String::as_str))
        .find_map(install_parts)
}

/// The registry id and version folder in the path of an installed file.
fn install_parts(path: &str) -> Option<(&str, &str)> {
    let mut parts = path.split(['/', '\\']);
    parts.find(|part| *part == REGISTRY_DIR)?;
    let id = parts.next().filter(|part| !part.is_empty())?;
    let version = parts.next().filter(|part| !part.is_empty())?;
    // The path goes on to a file inside the install.
    parts.next().map(|_| (id, version))
}

/// The program of a configured agent that runs a provider rein knows: its
/// command, and the script when a runtime runs one (`node …/index.js`, how a
/// registry's npm package starts on Windows).
///
/// `None` for a command that reaches the provider another way, such as `npx`.
/// Its arguments are the person's own and can be private, so no other
/// argument than a registry install's script is ever returned.
pub fn program_of(agent: &AcpAgentSpec) -> Option<(&str, Option<&str>)> {
    let provider = provider_for(agent)?;
    let command = agent.command.trim();
    if install_parts(command).is_some() {
        return Some((command, None));
    }
    if registry_install_of(agent).is_none() {
        return file_stem(command)
            .eq_ignore_ascii_case(provider.command)
            .then_some((command, None));
    }
    // A whole path, so a flag that only contains one is not taken for it.
    let script = agent.args.first().map(String::as_str).filter(|script| {
        script.starts_with(['/', '\\'])
            || matches!(script.as_bytes(), [drive, b':', b'/' | b'\\', ..]
                if drive.is_ascii_alphabetic())
    })?;
    Some((command, Some(script)))
}

fn file_stem(command: &str) -> &str {
    let name = command.trim().rsplit(['/', '\\']).next().unwrap_or("");
    match name.rsplit_once('.') {
        Some((stem, extension))
            if ["exe", "cmd", "bat"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known)) =>
        {
            stem
        }
        _ => name,
    }
}

/// Where a configured agent's permission level is.
pub(crate) fn permissions_for(agent: &AcpAgentSpec) -> AcpPermissions {
    // The SDK bridge exposes Rein's explicit permission choices. Do not
    // interpret them as the vendor CLI's (often very different) modes.
    if crate::sdk::identify(agent).is_some() {
        return AcpPermissions::Modes(&[
            ("ask", RuntimeMode::ApprovalRequired),
            ("accept-edits", RuntimeMode::AutoAcceptEdits),
            ("plan", RuntimeMode::Plan),
            ("full", RuntimeMode::FullAccess),
        ]);
    }
    provider_for(agent)
        .map(|provider| provider.permissions)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(command: &str, args: &[&str]) -> AcpAgentSpec {
        AcpAgentSpec {
            id: "mine".into(),
            name: "Mine".into(),
            command: command.into(),
            args: args.iter().map(|arg| (*arg).into()).collect(),
            env: Default::default(),
            working_dir: AcpWorkingDir::ThreadWorkspace,
        }
    }

    fn id(command: &str, args: &[&str]) -> Option<&'static str> {
        provider_for(&agent(command, args)).map(|provider| provider.id)
    }

    #[test]
    fn a_provider_is_known_by_what_it_runs() {
        assert_eq!(id("copilot", &["--acp"]), Some("copilot"));
        assert_eq!(id("/opt/bin/kiro-cli", &["acp"]), Some("kiro"));
        assert_eq!(id("C:\\Tools\\Muse.exe", &["acp"]), Some("muse"));
        assert_eq!(id("npx", &["-y", "pi-acp@0.0.36"]), Some("pi-acp"));
        assert_eq!(id("pi-acp", &[]), Some("pi-acp"));
        assert_eq!(id("npx", &["@github/copilot", "--acp"]), Some("copilot"));
        assert_eq!(id("npx", &["-y", "pi-acp-fork"]), None);
        assert_eq!(id("dsh", &["--profile", "acp"]), None);
    }

    #[test]
    fn pi_is_its_own_rpc_mode_and_nothing_else() {
        assert_eq!(id("pi", &["--mode", "rpc"]), Some("pi"));
        assert_eq!(
            id("/opt/bin/pi", &["--no-mcp", "--mode", "rpc"]),
            Some("pi")
        );
        // Neither a program that shares the name nor Pi's other modes.
        assert_eq!(id("pi", &[]), None);
        assert_eq!(id("pi", &["acp"]), None);
        assert_eq!(id("pi", &["--mode", "json"]), None);
        let script =
            "C:\\npm\\node_modules\\@earendil-works\\pi-coding-agent\\dist\\bundle\\cli.js";
        assert_eq!(id("node", &[script, "--mode", "rpc"]), Some("pi"));
        assert_eq!(id("node", &[script]), None);
    }

    #[test]
    fn a_registry_install_is_known_by_its_folder() {
        let muse = agent("/data/acp-registry/muse-code/1.5.5-ab12cd34/muse", &["acp"]);
        assert_eq!(registry_install_of(&muse), Some("muse-code"));
        assert_eq!(registry_version_dir_of(&muse), Some("1.5.5-ab12cd34"));
        assert_eq!(
            provider_for(&muse).map(|provider| provider.id),
            Some("muse")
        );

        let script = "C:\\data\\acp-registry\\pi-acp\\0.0.36-ab12cd34\\node_modules\\index.js";
        assert_eq!(id("C:\\node\\node.exe", &[script]), Some("pi-acp"));

        // Another agent's install is not a provider, whatever its file is called.
        let other = agent("/data/acp-registry/goose/1.0.0-ab12cd34/fx", &[]);
        assert_eq!(registry_install_of(&other), Some("goose"));
        assert!(provider_for(&other).is_none());
        assert_eq!(registry_install_of(&agent("acp-registry", &[])), None);
    }

    #[test]
    fn a_program_is_the_command_and_an_installed_script() {
        let program = |command: &str, args: &[&str]| {
            let agent = agent(command, args);
            program_of(&agent)
                .map(|(command, script)| (command.to_owned(), script.map(str::to_owned)))
        };
        let only = |command: &str| Some((command.to_owned(), None));
        assert_eq!(program("copilot", &["--acp"]), only("copilot"));
        assert_eq!(program("/opt/kiro-cli", &["acp"]), only("/opt/kiro-cli"));
        let muse = "/data/acp-registry/muse-code/1.5.5-ab12cd34/muse";
        assert_eq!(program(muse, &["acp"]), only(muse));
        let script = "C:\\data\\acp-registry\\github-copilot-cli\\1.0.0-ab12cd34\\index.js";
        assert_eq!(
            program("node", &[script, "--acp"]),
            Some(("node".to_owned(), Some(script.to_owned())))
        );
        // Another way to the provider: its arguments stay private.
        assert_eq!(program("npx", &["@github/copilot", "--acp"]), None);
        let flag = "--key=secret/acp-registry/github-copilot-cli/1.0.0-ab12cd34/index.js";
        assert_eq!(program("node", &[flag]), None);
        assert_eq!(program("dsh", &["acp"]), None);
    }

    #[test]
    fn each_provider_offers_exactly_the_levels_it_maps() {
        let mut ids = std::collections::HashSet::new();
        for provider in known() {
            assert!(ids.insert(provider.id), "{} is listed twice", provider.id);
            let mut mapped: Vec<RuntimeMode> = match provider.permissions {
                AcpPermissions::Modes(values)
                | AcpPermissions::Option { values, .. }
                | AcpPermissions::Launch { values, .. } => {
                    values.iter().map(|(_, mode)| *mode).collect()
                }
                AcpPermissions::Always(mode) => vec![mode],
                AcpPermissions::Advertised => panic!("{} maps nothing", provider.id),
            };
            assert_eq!(mapped.len(), provider.modes.len(), "{}", provider.id);
            mapped.retain(|mode| !provider.modes.contains(mode));
            assert!(mapped.is_empty(), "{} hides {mapped:?}", provider.id);
            // The definition finds itself, or its own rules would not apply.
            assert_eq!(
                provider_for(&provider.agent()).map(|found| found.id),
                Some(provider.id)
            );
        }
    }
}
