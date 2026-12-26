//! Finding `adb`, `emulator`, `xcrun`, `serve-sim` and `agent-device`
//! (ADR-153).
//!
//! Detection reads only the environment it is given, so tests point it at a
//! folder with a fake `adb` instead of changing the process's own `PATH`. It
//! runs again for every listing: a tool installed while the daemon runs is
//! found without a restart.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use rein_protocol::{DeviceTool, DeviceToolState, DeviceToolStatus};

/// The environment detection reads.
#[derive(Clone, Debug, Default)]
pub struct ToolEnv {
    /// `PATH`.
    pub path: Option<OsString>,
    /// `ANDROID_HOME`.
    pub android_home: Option<PathBuf>,
    /// `ANDROID_SDK_ROOT`.
    pub android_sdk_root: Option<PathBuf>,
    /// The person's home folder.
    pub home: Option<PathBuf>,
    /// `LOCALAPPDATA` (Windows).
    pub local_app_data: Option<PathBuf>,
    /// The operating system, as `std::env::consts::OS` names it.
    pub os: &'static str,
    /// Whether an emulator started here can open a window (macOS and
    /// Windows always; Linux with `DISPLAY` or `WAYLAND_DISPLAY`).
    pub has_display: bool,
    /// Inside WSL, the Windows users folder (`/mnt/c/Users`): the Android
    /// SDK usually lives on the Windows side, and its `adb.exe` runs from
    /// Linux through interop.
    pub wsl_users: Option<PathBuf>,
}

impl ToolEnv {
    /// The daemon's own environment.
    pub fn from_process() -> Self {
        let os = std::env::consts::OS;
        let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        Self {
            path: var("PATH"),
            android_home: var("ANDROID_HOME").map(PathBuf::from),
            android_sdk_root: var("ANDROID_SDK_ROOT").map(PathBuf::from),
            home: var("HOME")
                .or_else(|| var("USERPROFILE"))
                .map(PathBuf::from),
            local_app_data: var("LOCALAPPDATA").map(PathBuf::from),
            os,
            has_display: os != "linux"
                || var("DISPLAY").is_some()
                || var("WAYLAND_DISPLAY").is_some(),
            wsl_users: (os == "linux" && var("WSL_DISTRO_NAME").is_some())
                .then(|| PathBuf::from("/mnt/c/Users")),
        }
    }

    /// The file names a tool goes by here: `adb.exe` on Windows, `adb`
    /// elsewhere, and in WSL `adb` and then the Windows `adb.exe`.
    fn exes(&self, name: &str) -> Vec<String> {
        if self.os == "windows" {
            vec![format!("{name}.exe")]
        } else if self.wsl_users.is_some() {
            vec![name.to_owned(), format!("{name}.exe")]
        } else {
            vec![name.to_owned()]
        }
    }

    /// Android SDK folders to look in, most specific first.
    fn sdk_roots(&self) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        roots.extend(self.android_home.clone());
        roots.extend(self.android_sdk_root.clone());
        match self.os {
            "macos" => roots.extend(self.home.as_ref().map(|h| h.join("Library/Android/sdk"))),
            "windows" => roots.extend(
                self.local_app_data
                    .as_ref()
                    .map(|d| d.join("Android").join("Sdk")),
            ),
            _ => roots.extend(self.home.as_ref().map(|h| h.join("Android/Sdk"))),
        }
        // WSL: each Windows user's usual SDK folder, after the Linux one.
        if let Some(users) = &self.wsl_users
            && let Ok(entries) = std::fs::read_dir(users)
        {
            let mut found: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path().join("AppData/Local/Android/Sdk"))
                .filter(|sdk| sdk.is_dir())
                .collect();
            found.sort();
            roots.extend(found);
        }
        roots
    }

    fn on_path(&self, name: &str) -> Option<PathBuf> {
        self.first_on_path(&self.exes(name))
    }

    /// A program npm installs: a script, which on Windows is a `.cmd`.
    fn npm_tool(&self, name: &str) -> Option<PathBuf> {
        self.first_on_path(&[if self.os == "windows" {
            format!("{name}.cmd")
        } else {
            name.to_owned()
        }])
    }

    /// The system `ssh`, for device hosts.
    pub fn ssh(&self) -> Option<PathBuf> {
        self.on_path("ssh")
    }

    fn first_on_path(&self, exes: &[String]) -> Option<PathBuf> {
        let path = self.path.as_ref()?;
        exes.iter().find_map(|exe| {
            std::env::split_paths(path)
                .map(|dir| dir.join(exe))
                .find(|candidate| is_file(candidate))
        })
    }

    fn in_sdk(&self, sub: &str, name: &str) -> Option<PathBuf> {
        let exes = self.exes(name);
        self.sdk_roots().into_iter().find_map(|root| {
            exes.iter()
                .map(|exe| root.join(sub).join(exe))
                .find(|candidate| is_file(candidate))
        })
    }
}

fn is_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

/// Where each tool is, when it is there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Toolchain {
    /// `adb`.
    pub adb: Option<PathBuf>,
    /// The Android Emulator.
    pub emulator: Option<PathBuf>,
    /// `xcrun` (macOS only).
    pub xcrun: Option<PathBuf>,
    /// `serve-sim` (macOS only): input to Simulators.
    pub serve_sim: Option<PathBuf>,
    /// `agent-device`: the command an agent drives an open device with.
    pub agent_device: Option<PathBuf>,
    /// Whether this is a Mac.
    pub macos: bool,
}

impl Toolchain {
    /// Looks for every tool.
    ///
    /// `adb` comes from `PATH` first (the person's choice), then the SDK
    /// folders. The emulator comes from the SDK's `emulator/` folder first:
    /// an `emulator` on `PATH` is often the old `tools/emulator` stub.
    pub fn detect(env: &ToolEnv) -> Self {
        let in_sdk = |sub: &str, name: &str| env.in_sdk(sub, name);
        let macos = env.os == "macos";
        Self {
            adb: env
                .on_path("adb")
                .or_else(|| in_sdk("platform-tools", "adb")),
            emulator: in_sdk("emulator", "emulator").or_else(|| env.on_path("emulator")),
            xcrun: macos
                .then(|| {
                    env.on_path("xcrun")
                        .or_else(|| Some(PathBuf::from("/usr/bin/xcrun")).filter(|p| is_file(p)))
                })
                .flatten(),
            serve_sim: macos.then(|| env.npm_tool("serve-sim")).flatten(),
            agent_device: env.npm_tool("agent-device"),
            macos,
        }
    }

    /// Each tool's state, for the view.
    pub fn statuses(&self) -> Vec<DeviceToolStatus> {
        let found = |path: &Option<PathBuf>| {
            if path.is_some() {
                DeviceToolState::Found
            } else {
                DeviceToolState::Missing
            }
        };
        vec![
            DeviceToolStatus {
                tool: DeviceTool::Adb,
                state: found(&self.adb),
            },
            DeviceToolStatus {
                tool: DeviceTool::Emulator,
                state: found(&self.emulator),
            },
            DeviceToolStatus {
                tool: DeviceTool::Simctl,
                state: if self.macos {
                    found(&self.xcrun)
                } else {
                    DeviceToolState::Unsupported
                },
            },
            DeviceToolStatus {
                tool: DeviceTool::ServeSim,
                state: if self.macos {
                    found(&self.serve_sim)
                } else {
                    DeviceToolState::Unsupported
                },
            },
            DeviceToolStatus {
                tool: DeviceTool::AgentDevice,
                state: found(&self.agent_device),
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"").unwrap();
    }

    fn env(os: &'static str) -> ToolEnv {
        ToolEnv {
            os,
            has_display: true,
            ..ToolEnv::default()
        }
    }

    #[test]
    fn adb_on_path_wins_over_the_sdk() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        let sdk = dir.path().join("sdk");
        touch(&bin.join("adb"));
        touch(&sdk.join("platform-tools/adb"));
        touch(&sdk.join("emulator/emulator"));
        let tools = Toolchain::detect(&ToolEnv {
            path: Some(std::env::join_paths([&bin]).unwrap()),
            android_home: Some(sdk.clone()),
            ..env("linux")
        });
        assert_eq!(tools.adb, Some(bin.join("adb")));
        assert_eq!(tools.emulator, Some(sdk.join("emulator/emulator")));
        assert_eq!(tools.xcrun, None);
    }

    #[test]
    fn the_usual_sdk_folder_is_found_without_android_home() {
        let dir = tempfile::tempdir().unwrap();
        touch(&dir.path().join("Library/Android/sdk/platform-tools/adb"));
        let tools = Toolchain::detect(&ToolEnv {
            home: Some(dir.path().to_path_buf()),
            ..env("macos")
        });
        assert!(tools.adb.is_some());
        assert_eq!(tools.emulator, None);
    }

    #[test]
    fn windows_looks_for_exe_names_under_local_app_data() {
        let dir = tempfile::tempdir().unwrap();
        touch(&dir.path().join("Android/Sdk/platform-tools/adb.exe"));
        let tools = Toolchain::detect(&ToolEnv {
            local_app_data: Some(dir.path().to_path_buf()),
            ..env("windows")
        });
        assert_eq!(
            tools.adb,
            Some(dir.path().join("Android/Sdk/platform-tools/adb.exe"))
        );
    }

    #[test]
    fn wsl_finds_the_windows_sdk_and_adb_exe_on_path() {
        let dir = tempfile::tempdir().unwrap();
        let users = dir.path().join("Users");
        let sdk = users.join("Ada Lovelace/AppData/Local/Android/Sdk");
        touch(&sdk.join("platform-tools/adb.exe"));
        touch(&sdk.join("emulator/emulator.exe"));
        let wsl = ToolEnv {
            wsl_users: Some(users.clone()),
            ..env("linux")
        };
        let tools = Toolchain::detect(&wsl);
        assert_eq!(tools.adb, Some(sdk.join("platform-tools/adb.exe")));
        assert_eq!(tools.emulator, Some(sdk.join("emulator/emulator.exe")));

        // `adb.exe` on PATH (Windows' PATH is appended in WSL) wins.
        let bin = dir.path().join("bin");
        touch(&bin.join("adb.exe"));
        let tools = Toolchain::detect(&ToolEnv {
            path: Some(std::env::join_paths([&bin]).unwrap()),
            ..wsl
        });
        assert_eq!(tools.adb, Some(bin.join("adb.exe")));

        // Plain Linux does not go looking for Windows programs.
        let tools = Toolchain::detect(&ToolEnv {
            path: Some(std::env::join_paths([&bin]).unwrap()),
            ..env("linux")
        });
        assert_eq!(tools.adb, None);
    }

    #[test]
    fn statuses_say_what_is_missing_and_what_this_os_lacks() {
        let tools = Toolchain::default();
        let states: Vec<_> = tools.statuses().into_iter().map(|s| s.state).collect();
        assert_eq!(
            states,
            vec![
                DeviceToolState::Missing,
                DeviceToolState::Missing,
                DeviceToolState::Unsupported,
                DeviceToolState::Unsupported,
                DeviceToolState::Missing
            ]
        );
        let mac = Toolchain {
            macos: true,
            ..Toolchain::default()
        };
        assert_eq!(mac.statuses()[2].state, DeviceToolState::Missing);
        assert_eq!(mac.statuses()[3].state, DeviceToolState::Missing);
    }

    #[test]
    fn serve_sim_is_only_looked_for_on_a_mac_and_npm_tools_are_cmd_files_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["serve-sim", "agent-device", "agent-device.cmd"] {
            touch(&dir.path().join(name));
        }
        let detect = |os| {
            Toolchain::detect(&ToolEnv {
                path: Some(std::env::join_paths([dir.path()]).unwrap()),
                ..env(os)
            })
        };
        assert_eq!(
            detect("macos").serve_sim,
            Some(dir.path().join("serve-sim"))
        );
        assert_eq!(detect("linux").serve_sim, None);
        assert_eq!(
            detect("linux").agent_device,
            Some(dir.path().join("agent-device"))
        );
        assert_eq!(
            detect("windows").agent_device,
            Some(dir.path().join("agent-device.cmd"))
        );
    }
}
