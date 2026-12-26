//! The provider catalog: the agents rein knows by name, as this host has them.
//!
//! Reading it looks for executables on `PATH` and starts nothing.

use rein_harness::acp_providers::{ACP_PROVIDERS, AcpProvider, program_of, provider_for};
use rein_harness::setup::Platform;
use rein_protocol::{AcpAgentSpec, ProviderCatalogEntry};

use super::{AcpAgentService, lock, resolve_acp_command};

impl AcpAgentService {
    /// Every provider rein knows, in the order Settings shows them.
    pub fn provider_catalog(&self) -> Vec<ProviderCatalogEntry> {
        // Copied out first: looking on PATH must not hold up an edit.
        let configured: Vec<AcpAgentSpec> = lock(&self.agents)
            .iter()
            .map(|agent| agent.spec.clone())
            .collect();
        let native = super::sdk::catalog(&self.path, &configured);
        ACP_PROVIDERS
            .iter()
            .map(|provider| {
                entry(provider, &configured, Platform::current(), &|command| {
                    resolve_acp_command(command).map(|path| path.display().to_string())
                })
            })
            .chain(native)
            .collect()
    }
}

fn entry(
    provider: &AcpProvider,
    configured: &[AcpAgentSpec],
    platform: Platform,
    find: &dyn Fn(&str) -> Option<String>,
) -> ProviderCatalogEntry {
    let path = find(provider.command);
    let mut missing = Vec::new();
    if path.is_none() {
        missing.push(provider.command.to_owned());
    }
    if let Some(required) = provider.requires
        && find(required).is_none()
    {
        missing.push(required.to_owned());
    }
    let running: Vec<&AcpAgentSpec> = configured
        .iter()
        .filter(|agent| provider_for(agent).is_some_and(|found| found.id == provider.id))
        .collect();
    ProviderCatalogEntry {
        id: provider.id.to_owned(),
        name: provider.name.to_owned(),
        agent: provider.agent(),
        path,
        missing,
        configured: running.iter().map(|agent| agent.id.clone()).collect(),
        registry_id: provider.registry_id.map(str::to_owned),
        install_command: provider.install_command(platform).map(str::to_owned),
        sign_in_command: running
            .iter()
            .find_map(|agent| sign_in_with(provider, agent, platform, find))
            .unwrap_or_else(|| provider.sign_in.to_owned()),
        docs_url: provider.docs_url.to_owned(),
        modes: provider.modes.to_vec(),
        limitations: provider.limitations.to_vec(),
    }
}

/// The command that signs in with the program `agent` really starts. One
/// installed from the registry is not on `PATH`, so the vendor's own command
/// would not find it. `None` when its program is not here, or cannot be
/// written as a command that is safe to paste.
fn sign_in_with(
    provider: &AcpProvider,
    agent: &AcpAgentSpec,
    platform: Platform,
    find: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let (command, script) = program_of(agent)?;
    let found = find(command)?;
    let is_path = command.contains(['/', '\\']);
    if !is_path && script.is_none() {
        return Some(provider.sign_in.to_owned());
    }
    // As configured when it is a whole path: what it links to can be a
    // program that acts by the name it is called. A terminal need not have
    // the daemon's `PATH` or read a quoted `~`, so the rest is as found.
    let program = if is_path && !command.starts_with('~') {
        command
    } else {
        &found
    };
    let words: Vec<&str> = std::iter::once(program).chain(script).collect();
    // rein's own text, so only the paths before it need quoting.
    let action = provider.sign_in.strip_prefix(provider.command)?;
    Some(format!("{}{action}", typed(&words, platform)?))
}

/// `words` as one command line for a POSIX shell, or for PowerShell on
/// Windows. Paths can hold names a publisher chose, so whatever is not plain
/// is quoted. A control character cannot be made safe to paste: `None`.
pub(super) fn typed(words: &[&str], platform: Platform) -> Option<String> {
    if words.iter().any(|word| word.contains(char::is_control)) {
        return None;
    }
    if platform == Platform::Posix {
        let words: Vec<String> = words.iter().map(|word| posix_word(word)).collect();
        return Some(words.join(" "));
    }
    let words: Vec<String> = words.iter().map(|word| without_verbatim(word)).collect();
    if words.iter().all(|word| is_plain_on_windows(word)) {
        // The same line works in PowerShell and in cmd.
        return Some(words.join(" "));
    }
    // `&` runs a quoted name. cmd refuses a line that starts with it, so a
    // line meant for PowerShell is never half read there.
    let words: Vec<String> = words.iter().map(|word| powershell_word(word)).collect();
    Some(format!("& {}", words.join(" ")))
}

fn posix_word(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+:@".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word.to_owned();
    }
    let mut quoted = String::from("'");
    for c in word.chars() {
        if matches!(c, '\'' | '\\') {
            // Outside the quotes, where fish reads it the same way as sh.
            quoted.push_str("'\\");
            quoted.push(c);
            quoted.push('\'');
        } else {
            quoted.push(c);
        }
    }
    quoted.push('\'');
    quoted
}

fn is_plain_on_windows(word: &str) -> bool {
    word.starts_with(|first: char| first.is_ascii_alphanumeric())
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "\\:._-@~".contains(c))
}

fn powershell_word(word: &str) -> String {
    let mut quoted = String::from("'");
    for c in word.chars() {
        quoted.push(c);
        // PowerShell ends the text at a typographic quote too.
        if matches!(c, '\'' | '\u{2018}'..='\u{201B}') {
            quoted.push(c);
        }
    }
    quoted.push('\'');
    quoted
}

/// A Windows path without the `\\?\` a resolved one starts with, which
/// PowerShell does not always run.
fn without_verbatim(path: &str) -> String {
    match path.strip_prefix(r"\\?\") {
        Some(rest) => match rest.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}"),
            None if rest.as_bytes().get(1) == Some(&b':') => rest.to_owned(),
            None => path.to_owned(),
        },
        None => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use rein_harness::acp_providers::PI_ACP;

    use super::*;

    fn provider(id: &str) -> &'static AcpProvider {
        ACP_PROVIDERS
            .iter()
            .find(|provider| provider.id == id)
            .expect("a known provider")
    }

    #[test]
    fn an_entry_names_everything_the_agent_still_needs() {
        let adapter_only = |command: &str| (command == "pi-acp").then(|| "/bin/pi-acp".to_owned());
        let bridge = entry(&PI_ACP, &[], Platform::Posix, &adapter_only);
        assert_eq!(bridge.path.as_deref(), Some("/bin/pi-acp"));
        assert_eq!(bridge.missing, ["pi"], "the adapter cannot run without pi");
        // Pi itself needs nothing beside it, and the bridge is not Pi.
        let pi = entry(provider("pi"), &[], Platform::Posix, &adapter_only);
        assert_eq!(pi.missing, ["pi"]);
        assert_eq!(pi.registry_id, None, "the registry lists only the bridge");
        let pi_only = |command: &str| (command == "pi").then(|| "/bin/pi".to_owned());
        let pi = entry(provider("pi"), &[PI_ACP.agent()], Platform::Posix, &pi_only);
        assert!(pi.missing.is_empty());
        assert!(pi.configured.is_empty());
        assert_eq!(pi.agent.args, ["--mode", "rpc"]);

        let nothing = entry(provider("fx"), &[], Platform::Windows, &|_| None);
        assert_eq!(nothing.missing, ["fx"]);
        assert_eq!(nothing.install_command, None, "fx has no Windows build");
    }

    /// `id` configured to start this way.
    fn started(id: &str, command: &str, args: &[&str]) -> AcpAgentSpec {
        let mut agent = provider(id).agent();
        agent.command = command.into();
        agent.args = args.iter().map(|arg| (*arg).to_owned()).collect();
        agent
    }

    #[test]
    fn a_registry_install_signs_in_with_its_own_program() {
        // Only whole paths are found: nothing is on `PATH`.
        let installed = |command: &str| {
            command
                .contains(['/', '\\'])
                .then(|| "/resolved/elsewhere".to_owned())
        };
        let sign_in = |agent: AcpAgentSpec| {
            let known = provider_for(&agent).expect("a known provider");
            entry(known, &[agent], Platform::Posix, &installed).sign_in_command
        };
        let kiro = "/data/acp-registry/kiro/3.14.0-ab12cd34/bin/kiro-cli";
        assert_eq!(
            sign_in(started("kiro", kiro, &["acp"])),
            format!("{kiro} login")
        );
        let muse = "/My Data/acp-registry/muse-code/1.5.5-ab12cd34/muse";
        assert_eq!(
            sign_in(started("muse", muse, &["acp"])),
            format!("'{muse}' login")
        );
        // A quoted `~` would not be the home folder.
        assert_eq!(
            sign_in(started("fx", "~/bin/fx", &["acp"])),
            "/resolved/elsewhere login"
        );
        // Its arguments are the person's, and this row is not only for admins.
        assert_eq!(
            sign_in(started("copilot", "npx", &["@github/copilot", "--key=x"])),
            "copilot login"
        );
        // The install is gone: nothing better than the vendor's own command.
        let gone = started("kiro", kiro, &["acp"]);
        let gone = entry(provider("kiro"), &[gone], Platform::Posix, &|_| None);
        assert_eq!(gone.sign_in_command, "kiro-cli login");
    }

    #[test]
    fn a_registry_script_signs_in_through_its_runtime() {
        let here = |command: &str| {
            Some(match command {
                "node" => r"\\?\C:\nodejs\node.exe".to_owned(),
                other => other.to_owned(),
            })
        };
        let sign_in = |script: &str| {
            let agent = started("copilot", "node", &[script, "--acp", "--private"]);
            entry(provider("copilot"), &[agent], Platform::Windows, &here).sign_in_command
        };
        let folder = r"acp-registry\github-copilot-cli\1.0.0-ab12cd34\index.js";
        assert_eq!(
            sign_in(&format!(r"C:\rein\{folder}")),
            format!(r"C:\nodejs\node.exe C:\rein\{folder} login")
        );
        assert_eq!(
            sign_in(&format!(r"C:\My Data\{folder}")),
            format!(r"& 'C:\nodejs\node.exe' 'C:\My Data\{folder}' login")
        );
    }

    #[test]
    fn a_command_on_path_signs_in_as_the_vendor_writes_it() {
        let here = |command: &str| Some(format!("/usr/bin/{command}"));
        let known = provider("kiro");
        let added = entry(known, &[known.agent()], Platform::Posix, &here);
        assert_eq!(added.sign_in_command, "kiro-cli login");
        assert_eq!(
            entry(known, &[], Platform::Posix, &here).sign_in_command,
            "kiro-cli login"
        );
    }

    #[test]
    fn names_a_publisher_chose_cannot_become_commands() {
        let posix = |word: &str| typed(&[word], Platform::Posix);
        assert_eq!(posix("/a/$(id);b").as_deref(), Some("'/a/$(id);b'"));
        assert_eq!(posix("/a/it's").as_deref(), Some(r"'/a/it'\''s'"));
        assert_eq!(posix(r"/a/x\").as_deref(), Some(r"'/a/x'\\''"));

        let windows = |word: &str| typed(&[word], Platform::Windows);
        assert_eq!(windows(r"C:\a&b").as_deref(), Some(r"& 'C:\a&b'"));
        assert_eq!(windows(r"C:\$env:X").as_deref(), Some(r"& 'C:\$env:X'"));
        assert_eq!(windows(r"C:\it's").as_deref(), Some(r"& 'C:\it''s'"));
        assert_eq!(
            windows("C:\\a\u{2019};b").as_deref(),
            Some("& 'C:\\a\u{2019}\u{2019};b'")
        );
        assert_eq!(
            windows(r"\\?\UNC\host\share\x").as_deref(),
            Some(r"& '\\host\share\x'")
        );
        for platform in [Platform::Posix, Platform::Windows] {
            assert_eq!(typed(&["/a\nb"], platform), None);
            assert_eq!(typed(&["/a", "/b\u{1b}[2J"], platform), None);
        }
    }

    #[test]
    fn every_sign_in_starts_with_the_providers_command() {
        for provider in ACP_PROVIDERS.iter().chain([&PI_ACP]) {
            assert!(
                provider
                    .sign_in
                    .strip_prefix(provider.command)
                    .is_some_and(|action| action.starts_with(' ')),
                "{}",
                provider.id
            );
        }
    }

    #[test]
    fn an_entry_lists_the_configured_agents_that_run_it() {
        let mut work = provider("copilot").agent();
        work.id = "work".into();
        let mut other = provider("copilot").agent();
        other.id = "other".into();
        other.command = "dsh".into();
        let copilot = entry(
            provider("copilot"),
            &[work, other],
            Platform::Posix,
            &|_| None,
        );
        assert_eq!(copilot.configured, ["work"]);
        // What Add sends is a configuration the daemon accepts.
        for provider in ACP_PROVIDERS {
            assert!(
                super::super::validated(provider.agent()).is_ok(),
                "{}",
                provider.id
            );
        }
    }
}
