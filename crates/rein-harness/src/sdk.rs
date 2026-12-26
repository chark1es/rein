//! Vendor SDKs hosted in a private Node process per session. Rein speaks
//! ACP to the host, which calls the SDK rather than the vendor's ACP CLI.

use std::path::Path;

use rein_protocol::{AcpAgentSpec, RuntimeMode};

/// The shared line protocol and permission dispatcher.
pub const BRIDGE: &str = include_str!("sdk/bridge.mjs");

/// A native driver and the exact SDK release it targets.
pub struct Sdk {
    /// Distinct from the CLI id so both can be configured.
    pub id: &'static str,
    /// Provider picker label.
    pub name: &'static str,
    /// npm package and exact version.
    pub package: &'static str,
    /// Version used for setup and validated before loading the SDK.
    pub version: &'static str,
    /// The vendor-specific implementation, installed beside the bridge.
    pub driver: &'static str,
    /// Permission levels the implementation supports.
    pub modes: &'static [RuntimeMode],
    /// Vendor setup reference.
    pub docs: &'static str,
    /// Optional CLI sign-in command.
    pub sign_in: &'static str,
}

/// Entries offered in addition to the vendor CLI launchers.
pub static SDKS: &[Sdk] = &[
    Sdk {
        id: "copilot-sdk",
        name: "GitHub Copilot SDK",
        package: "@microsoft/copilot-sdk",
        version: "2.0.16",
        driver: include_str!("sdk/copilot.mjs"),
        modes: &[RuntimeMode::ApprovalRequired, RuntimeMode::FullAccess],
        docs: "https://github.com/microsoft/copilot-sdk",
        sign_in: "copilot login",
    },
    Sdk {
        id: "cursor-sdk",
        name: "Cursor SDK",
        package: "@cursor/sdk",
        version: "1.7.0",
        driver: include_str!("sdk/cursor.mjs"),
        modes: &[RuntimeMode::Plan, RuntimeMode::FullAccess],
        docs: "https://www.npmjs.com/package/@cursor/sdk",
        sign_in: "",
    },
    Sdk {
        id: "muse-sdk",
        name: "Muse Code SDK",
        package: "@muse-code/sdk",
        version: "1.4.6",
        driver: include_str!("sdk/muse.mjs"),
        modes: &[RuntimeMode::AutoAcceptEdits, RuntimeMode::FullAccess],
        docs: "https://github.com/meta-models/muse-code-sdk",
        sign_in: "muse login",
    },
];

/// Only recognize the dedicated driver entry point, never a name chosen
/// for an unrelated agent by a user.
pub fn identify(agent: &AcpAgentSpec) -> Option<&'static Sdk> {
    let command = Path::new(&agent.command).file_stem()?.to_str()?;
    let [entry] = agent.args.as_slice() else {
        return None;
    };
    let path = Path::new(entry);
    if !command.eq_ignore_ascii_case("node") || !path.is_absolute() {
        return None;
    }
    SDKS.iter().find(|sdk| {
        path.ends_with(Path::new("provider-sdk").join(sdk.id).join("rein-sdk.mjs"))
    })
}
