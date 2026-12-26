//! Finding a Chromium and running it for rein alone (ADR-280).
//!
//! rein uses the program, never a person's browser: every start is a new
//! headless process with a data folder rein made, a home folder of its own
//! and an environment with nothing from the daemon's but what a program needs
//! to run. It cannot join a running browser (no debugging port is opened or
//! dialled), and the sandbox stays on: a computer where Chromium cannot
//! sandbox itself gets the browser's own words instead of a weaker one.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Names a Chromium goes by on `PATH`.
const PROGRAMS: &[&str] = &[
    "chromium",
    "chromium-browser",
    "google-chrome-stable",
    "google-chrome",
    "chrome",
    "microsoft-edge-stable",
    "microsoft-edge",
    "chrome-headless-shell",
];

/// Where macOS keeps them.
const MAC_APPS: &[&str] = &[
    "Chromium.app/Contents/MacOS/Chromium",
    "Google Chrome.app/Contents/MacOS/Google Chrome",
    "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
];

/// Names the program to use, when the ones above are not it.
pub const PROGRAM_ENV: &str = "REIN_CHROMIUM";

/// What the search reads. Tests point it at a folder of their own.
#[derive(Clone, Debug, Default)]
pub struct Env {
    /// `PATH`.
    pub path: Option<OsString>,
    /// [`PROGRAM_ENV`].
    pub program: Option<PathBuf>,
    /// The folders macOS keeps apps in.
    pub apps: Vec<PathBuf>,
    /// Variables the browser and `ffmpeg` may inherit.
    pub inherited: Vec<(OsString, OsString)>,
}

/// Variables a program here needs: none of them can hold a secret of the
/// daemon's.
const INHERITED: &[&str] = &[
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TMPDIR",
    "LD_LIBRARY_PATH",
    "FONTCONFIG_FILE",
    "FONTCONFIG_PATH",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

impl Env {
    /// The daemon's own.
    pub fn from_process() -> Self {
        let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        let apps = if cfg!(target_os = "macos") {
            let mut apps = vec![PathBuf::from("/Applications")];
            apps.extend(var("HOME").map(|home| PathBuf::from(home).join("Applications")));
            apps
        } else {
            Vec::new()
        };
        Self {
            path: var("PATH"),
            program: var(PROGRAM_ENV).map(PathBuf::from),
            apps,
            inherited: INHERITED
                .iter()
                .filter_map(|name| Some((OsString::from(name), var(name)?)))
                .collect(),
        }
    }

    /// `name` on `PATH`.
    fn on_path(&self, name: &str) -> Option<PathBuf> {
        std::env::split_paths(self.path.as_ref()?)
            .filter(|folder| folder.is_absolute())
            .map(|folder| folder.join(name))
            .find(|file| runnable(file))
    }

    /// The browser. Looked for every time, so one installed meanwhile is
    /// found. A program the person named is the only one tried.
    pub fn browser(&self) -> Option<PathBuf> {
        if let Some(program) = &self.program {
            return (program.is_absolute() && runnable(program)).then(|| program.clone());
        }
        PROGRAMS
            .iter()
            .find_map(|name| self.on_path(name))
            .or_else(|| {
                self.apps.iter().find_map(|folder| {
                    MAC_APPS
                        .iter()
                        .map(|app| folder.join(app))
                        .find(|file| runnable(file))
                })
            })
    }

    /// `ffmpeg`, which recordings need.
    pub fn ffmpeg(&self) -> Option<PathBuf> {
        self.on_path("ffmpeg")
    }
}

fn runnable(file: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(file) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// The browser's arguments. `data` is its data folder.
pub fn arguments(data: &Path, language: Option<&str>) -> Vec<OsString> {
    let mut folder = OsString::from("--user-data-dir=");
    folder.push(data);
    let mut args: Vec<OsString> = vec![
        "--headless=new".into(),
        "--remote-debugging-pipe".into(),
        folder,
    ];
    args.extend(
        [
            "--no-first-run",
            "--no-default-browser-check",
            "--no-startup-window",
            // Nothing of the person's: no sync, no extensions, no keyring.
            "--disable-sync",
            "--disable-extensions",
            "--disable-default-apps",
            "--password-store=basic",
            "--use-mock-keychain",
            "--disable-save-password-bubble",
            // Nothing on its own to the network.
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-breakpad",
            "--disable-crash-reporter",
            "--no-pings",
            // Every tab has a window nobody sees, and all of them draw.
            "--disable-backgrounding-occluded-windows",
            "--disable-renderer-backgrounding",
            "--disable-background-timer-throttling",
            "--mute-audio",
        ]
        .map(OsString::from),
    );
    if let Some(language) = language {
        args.push(format!("--lang={language}").into());
        args.push(format!("--accept-lang={language}").into());
    }
    args
}

/// A running browser process.
pub struct Process {
    /// The process. Dropping it kills it.
    pub child: tokio::process::Child,
    /// The last line it wrote to standard error, for a start that failed.
    pub last_words: std::sync::Arc<std::sync::Mutex<String>>,
}

/// Starts `program` with `folder` as its whole world, and returns our end of
/// the pipe it is driven by.
#[cfg(unix)]
pub fn launch(
    env: &Env,
    program: &Path,
    folder: &Path,
    language: Option<&str>,
) -> std::io::Result<(Process, tokio::net::UnixStream)> {
    use std::os::fd::AsRawFd as _;
    use std::process::Stdio;
    use std::sync::{Arc, Mutex, PoisonError};
    use tokio::io::AsyncBufReadExt as _;

    use super::profiles::private_dir;

    let (data, home) = (folder.join("data"), folder.join("home"));
    private_dir(&data)?;
    private_dir(&home)?;
    let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
    ours.set_nonblocking(true)?;
    let ours = tokio::net::UnixStream::from_std(ours)?;
    let theirs_fd = theirs.as_raw_fd();
    let mut command = tokio::process::Command::new(program);
    command
        .args(arguments(&data, language))
        .env_clear()
        .envs(env.inherited.iter().map(|(name, value)| (name, value)))
        // Its own home: no certificates, settings or caches of the person's.
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    // SAFETY: the hook runs between fork and exec and only calls fcntl and
    // dup2, which are async-signal-safe, on a descriptor that `theirs` keeps
    // open until after the spawn. It allocates nothing and takes no lock.
    unsafe {
        command.pre_exec(move || {
            // Out of the way of 3 and 4 first, so neither copy lands on it
            // and both lose close-on-exec. The browser reads commands on 3
            // and answers on 4.
            let high = libc::fcntl(theirs_fd, libc::F_DUPFD_CLOEXEC, 10);
            if high < 0 || libc::dup2(high, 3) < 0 || libc::dup2(high, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    // The browser holds the only other end now: its exit ends the pipe, and
    // ours closing ends the browser.
    drop(theirs);
    let last_words = Arc::new(Mutex::new(String::new()));
    if let Some(stderr) = child.stderr.take() {
        let last_words = Arc::clone(&last_words);
        tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(stderr).split(b'\n');
            while let Ok(Some(line)) = lines.next_segment().await {
                let line = String::from_utf8_lossy(&line).trim().to_owned();
                if !line.is_empty() {
                    *last_words.lock().unwrap_or_else(PoisonError::into_inner) =
                        line.chars().take(300).collect();
                }
            }
        });
    }
    Ok((Process { child, last_words }, ours))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn program(folder: &Path, name: &str, mode: u32) -> PathBuf {
        let file = folder.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
        file
    }

    #[test]
    fn a_browser_is_found_on_the_path_and_a_named_one_is_the_only_one_tried() {
        let dir = tempfile::tempdir().unwrap();
        program(dir.path(), "chromium", 0o644);
        let chrome = program(dir.path(), "google-chrome", 0o755);
        let mut env = Env {
            path: Some(dir.path().into()),
            ..Env::default()
        };
        assert_eq!(
            env.browser(),
            Some(chrome),
            "one that cannot run is passed over"
        );
        env.program = Some(dir.path().join("missing"));
        assert_eq!(env.browser(), None);
        env.program = Some("google-chrome".into());
        assert_eq!(env.browser(), None, "a relative name could be any program");
    }

    #[test]
    fn a_mac_app_is_found_without_a_path() {
        let dir = tempfile::tempdir().unwrap();
        let app = program(dir.path(), MAC_APPS[1], 0o755);
        let env = Env {
            apps: vec![dir.path().to_owned()],
            ..Env::default()
        };
        assert_eq!(env.browser(), Some(app));
    }

    /// The promises of ADR-280 that live on the command line.
    #[test]
    fn it_starts_on_a_pipe_in_a_folder_of_its_own_with_the_sandbox_on() {
        let args = arguments(Path::new("/data/x"), Some("de-DE"));
        let has = |arg: &str| args.iter().any(|a| a == arg);
        assert!(has("--remote-debugging-pipe") && has("--user-data-dir=/data/x"));
        assert!(has("--lang=de-DE"));
        for never in [
            "--remote-debugging-port",
            "--no-sandbox",
            "--profile-directory",
        ] {
            assert!(
                !args.iter().any(|a| a.to_string_lossy().starts_with(never)),
                "{never}"
            );
        }
    }

    /// The started program sees its own folder as home, the pipe on 3 and 4,
    /// and nothing of the daemon's environment but the few names above.
    #[tokio::test]
    async fn the_program_gets_the_pipe_and_a_clean_environment() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake");
        std::fs::write(
            &fake,
            "#!/bin/sh\nread -r line <&3\nprintf '%s|%s|%s' \"$line\" \"$HOME\" \"$(env | grep -c SECRET)\" >&4\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let folder = dir.path().join("world");
        let env = Env {
            inherited: vec![("PATH".into(), "/usr/bin:/bin".into())],
            ..Env::default()
        };
        let (mut process, mut pipe) = launch(&env, &fake, &folder, None).unwrap();
        pipe.write_all(b"hello\n").await.unwrap();
        let mut heard = String::new();
        pipe.read_to_string(&mut heard).await.unwrap();
        process.child.wait().await.unwrap();
        assert_eq!(heard, format!("hello|{}|0", folder.join("home").display()));
    }
}
