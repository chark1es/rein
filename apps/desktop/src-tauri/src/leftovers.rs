//! Finding a bundled `reind` this shell did not spawn.
//!
//! Before an update installs, every process running this install's bundled
//! daemon has to stop: on Windows the installer cannot replace a running
//! `reind.exe`, and anywhere the relaunched app would connect to the old
//! version. A leftover is one started by an earlier launch that crashed, or by
//! an update that failed before the daemon was stopped first.
//!
//! A process counts as this install's daemon only when the operating system's
//! own record of its executable says so, never its command line (anyone can
//! put any path in `argv[0]`), and only when it belongs to the current user:
//!
//! - Linux: `/proc/<pid>/exe`, owned by our uid. A binary that an update
//!   replaced reads as `<path> (deleted)` and still counts.
//! - macOS: `proc_pidpath`, with the owner uid from `proc_pidinfo`.
//! - Windows: `QueryFullProcessImageNameW`, in our logon session, compared
//!   case-insensitively.
//!
//! Paths compare canonicalized, so symlinks and `/private/var` style aliases
//! match. The identity is checked again right before every signal, so a pid
//! that was reused in between is never signalled.
//!
//! What this deliberately misses, because it is not this install:
//!
//! - a daemon started from `PATH` (installed with cargo, or by hand), or the
//!   sidecar fallback to `PATH` in `daemon::spawn_local`: its executable is
//!   somewhere else. The shell stops the one it spawned itself through its
//!   child handle; any other stays up;
//! - the daemon of another rein install (a second copy, or a system package
//!   next to an AppImage): a different executable path;
//! - a daemon run by another user, or a system service;
//! - a daemon inside a WSL distribution: a Linux process Windows does not list.
//!
//! On Linux an AppImage runs from a fresh `/tmp/.mount_*` directory on every
//! launch, so a leftover from an earlier launch has a different executable
//! path. It still counts when its environment names the same AppImage file
//! (`APPIMAGE`) and its executable sits at the same place inside its own mount
//! (`APPDIR`). Both are read from `/proc/<pid>/environ`, which the kernel only
//! shows to the process's owner.
//!
//! The bundled binary also counts under the names `reind update` gives it
//! while it moves it aside in the same folder (`reind.old.exe`,
//! `reind.failed.exe`, `reind.previous.exe`; no extension on Unix). Which
//! name a running daemon reports after such a rename depends on the system:
//! Linux's `/proc/<pid>/exe` and macOS's `proc_pidpath` follow the file to
//! its new name, while Windows' `QueryFullProcessImageNameW` usually keeps
//! the path the process started from. Matching both names is right either
//! way (ADR-099).

use std::path::{Path, PathBuf};

/// The bundled sidecar's path for this install: next to the shell binary,
/// where `tauri-plugin-shell` resolves `sidecar("reind")`.
pub fn bundled_sidecar_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let name = if cfg!(windows) { "reind.exe" } else { "reind" };
    Some(exe.parent()?.join(name))
}

/// The canonical form of `path`; for a file that no longer exists, its
/// canonical directory joined with its name; else `path` itself.
pub fn canonical(path: &Path) -> PathBuf {
    if let Ok(path) = std::fs::canonicalize(path) {
        return path;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => std::fs::canonicalize(parent)
            .map(|parent| parent.join(name))
            .unwrap_or_else(|_| path.to_path_buf()),
        _ => path.to_path_buf(),
    }
}

/// Who counts as this install's daemon.
#[derive(Clone, Debug)]
pub struct Identity {
    /// The bundled binary, canonicalized.
    binary: PathBuf,
    /// Set when this shell runs from an AppImage.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    appimage: Option<AppImage>,
}

/// How a leftover from an earlier mount of the same AppImage is recognised.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppImage {
    /// The AppImage file, canonicalized.
    file: PathBuf,
    /// The bundled binary's path inside the mount (`usr/bin/reind`).
    relative: PathBuf,
}

impl Identity {
    pub fn for_binary(binary: &Path) -> Self {
        let binary = canonical(binary);
        let appimage = appimage_identity(
            &binary,
            std::env::var_os("APPIMAGE").map(PathBuf::from).as_deref(),
            std::env::var_os("APPDIR").map(PathBuf::from).as_deref(),
        );
        Self { binary, appimage }
    }

    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// Every image path this install's daemon can run from: the bundled
    /// binary, then its moved-aside names.
    pub fn images(&self) -> Vec<PathBuf> {
        let mut images = vec![self.binary.clone()];
        images.extend(moved_aside_paths(&self.binary));
        images
    }

    /// Whether `image`, as the system reports a process's executable, is one
    /// of [`Identity::images`], compared with `key`.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    fn is_image(&self, image: &Path, key: impl Fn(&Path) -> String) -> bool {
        let image = key(image);
        self.images()
            .iter()
            .any(|candidate| key(candidate) == image)
    }
}

/// The tags `reind update` puts into the name of a binary it moves aside
/// (`crates/rein-daemon/src/update.rs`: `OLD_TAG`, `FAILED_TAG`,
/// `PREVIOUS_TAG`).
const MOVED_ASIDE_TAGS: [&str; 3] = ["old", "failed", "previous"];

/// The paths `binary` takes when `reind update` moves it aside: the tag goes
/// before the extension (`reind.old.exe`), or last without one
/// (`reind.old`). Mirrors the daemon's `sidecar_path`.
pub fn moved_aside_paths(binary: &Path) -> Vec<PathBuf> {
    let Some(name) = binary.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, Some(extension)),
        _ => (name, None),
    };
    MOVED_ASIDE_TAGS
        .iter()
        .map(|tag| {
            binary.with_file_name(match extension {
                Some(extension) => format!("{stem}.{tag}.{extension}"),
                None => format!("{stem}.{tag}"),
            })
        })
        .collect()
}

/// The AppImage identity of `binary`, when the shell runs from an AppImage
/// and the binary sits inside its mount.
fn appimage_identity(
    binary: &Path,
    appimage: Option<&Path>,
    appdir: Option<&Path>,
) -> Option<AppImage> {
    let (appimage, appdir) = (appimage?, appdir?);
    let relative = binary.strip_prefix(canonical(appdir)).ok()?;
    if relative.as_os_str().is_empty() {
        return None;
    }
    Some(AppImage {
        file: canonical(appimage),
        relative: relative.to_path_buf(),
    })
}

/// Linux appends ` (deleted)` to `/proc/<pid>/exe` once the file was replaced
/// or removed; the process still runs that install's binary.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn without_deleted_marker(link: &Path) -> PathBuf {
    let text = link.to_string_lossy();
    match text.strip_suffix(" (deleted)") {
        Some(stripped) => PathBuf::from(stripped),
        None => link.to_path_buf(),
    }
}

/// The value of `name` in a NUL-separated `/proc/<pid>/environ` dump.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn environ_value<'a>(environ: &'a [u8], name: &str) -> Option<&'a [u8]> {
    environ.split(|byte| *byte == 0).find_map(|entry| {
        let rest = entry.strip_prefix(name.as_bytes())?;
        rest.strip_prefix(b"=")
    })
}

#[cfg(unix)]
fn bytes_path(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}

/// Whether a process whose executable is `exe` and whose environment is
/// `environ` runs this AppImage's daemon from an earlier mount.
#[cfg(unix)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn is_appimage_leftover(exe: &Path, environ: &[u8], appimage: &AppImage) -> bool {
    let (Some(file), Some(appdir)) = (
        environ_value(environ, "APPIMAGE"),
        environ_value(environ, "APPDIR"),
    ) else {
        return false;
    };
    if file.is_empty() || appdir.is_empty() {
        return false;
    }
    canonical(&bytes_path(file)) == appimage.file
        && without_deleted_marker(exe) == bytes_path(appdir).join(&appimage.relative)
}

/// A comparison key for a Windows path: no `\\?\` prefix, backslashes,
/// lower case (NTFS paths are case-insensitive).
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_path_key(path: &str) -> String {
    let path = path.replace('/', "\\");
    let path = if let Some(rest) = path.strip_prefix("\\\\?\\UNC\\") {
        format!("\\\\{rest}")
    } else if let Some(rest) = path.strip_prefix("\\\\?\\") {
        rest.to_owned()
    } else {
        path
    };
    path.to_lowercase()
}

/// Every process below `root` in a `(pid, parent pid)` table, nearest
/// first. `root` itself is not included, and a cycle (a table read while
/// pids were reused) cannot loop.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn descendants(root: u32, table: &[(u32, u32)]) -> Vec<u32> {
    let mut found = Vec::new();
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        for &(pid, ppid) in table {
            if ppid == parent && pid != root && pid != 0 && !found.contains(&pid) {
                found.push(pid);
                frontier.push(pid);
            }
        }
    }
    found
}

/// The parent pid in a `/proc/<pid>/stat` line. The command name sits in
/// parentheses and may itself contain spaces and parentheses, so the fields
/// are read after the last `)`: state, then parent pid.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parent_from_stat(stat: &str) -> Option<u32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

// ---------------------------------------------------------------- Linux

#[cfg(target_os = "linux")]
impl Identity {
    /// Pids of live processes of this user running the bundled daemon.
    pub fn find(&self) -> Result<Vec<u32>, String> {
        let entries = std::fs::read_dir("/proc")
            .map_err(|error| format!("could not list processes: {error}"))?;
        let own = std::process::id();
        Ok(entries
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
            .filter(|pid| *pid != own && self.matches(*pid))
            .collect())
    }

    /// Whether `pid` is a live process of this user running the daemon.
    pub fn matches(&self, pid: u32) -> bool {
        use std::os::unix::fs::MetadataExt;
        let dir = PathBuf::from(format!("/proc/{pid}"));
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        if std::fs::metadata(&dir).map(|meta| meta.uid()).ok() != Some(uid) {
            return false;
        }
        // A zombie has no executable link, so it never matches.
        let Ok(exe) = std::fs::read_link(dir.join("exe")) else {
            return false;
        };
        if self.is_image(&without_deleted_marker(&exe), |path| {
            path.to_string_lossy().into_owned()
        }) {
            return true;
        }
        let Some(appimage) = &self.appimage else {
            return false;
        };
        std::fs::read(dir.join("environ"))
            .is_ok_and(|environ| is_appimage_leftover(&exe, &environ, appimage))
    }
}

/// `(pid, parent pid)` of every live process of this user.
#[cfg(target_os = "linux")]
pub fn own_processes() -> Result<Vec<(u32, u32)>, String> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let entries =
        std::fs::read_dir("/proc").map_err(|error| format!("could not list processes: {error}"))?;
    Ok(entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
            if entry.metadata().ok()?.uid() != uid {
                return None;
            }
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            Some((pid, parent_from_stat(&stat)?))
        })
        .collect())
}

// ---------------------------------------------------------------- macOS

#[cfg(target_os = "macos")]
impl Identity {
    /// Pids of live processes of this user running the bundled daemon.
    pub fn find(&self) -> Result<Vec<u32>, String> {
        let own = std::process::id();
        Ok(mac::all_pids()?
            .into_iter()
            .filter(|pid| *pid != own && self.matches(*pid))
            .collect())
    }

    /// Whether `pid` is a live process of this user running the daemon.
    pub fn matches(&self, pid: u32) -> bool {
        if mac::own_info(pid).is_none() {
            return false;
        }
        let Ok(pid) = libc::c_int::try_from(pid) else {
            return false;
        };
        let mut buffer = vec![0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: the buffer is as long as the size passed.
        let length =
            unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
        if length <= 0 {
            return false;
        }
        let image = canonical(&bytes_path(&buffer[..length as usize]));
        self.images().contains(&image)
    }
}

#[cfg(target_os = "macos")]
mod mac {
    /// Every pid on the system.
    pub fn all_pids() -> Result<Vec<u32>, String> {
        // SAFETY: a null buffer asks for the number of pids.
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if count <= 0 {
            return Err("could not list processes".to_owned());
        }
        // Room for processes started between the two calls.
        let mut pids = vec![0 as libc::pid_t; count as usize + 64];
        let bytes = (pids.len() * std::mem::size_of::<libc::pid_t>()) as libc::c_int;
        // SAFETY: the buffer is `bytes` long; the call writes at most that.
        let listed = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        if listed <= 0 {
            return Err("could not list processes".to_owned());
        }
        Ok(pids[..(listed as usize).min(pids.len())]
            .iter()
            .filter_map(|pid| u32::try_from(*pid).ok())
            .filter(|pid| *pid != 0)
            .collect())
    }

    /// The kernel's short record of `pid`, when it is a live process of
    /// this user.
    pub fn own_info(pid: u32) -> Option<libc::proc_bsdshortinfo> {
        let pid = libc::c_int::try_from(pid).ok()?;
        // SAFETY: zeroed is a valid proc_bsdshortinfo; the call writes at
        // most `size` bytes into it.
        let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdshortinfo>() as libc::c_int;
        let read = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDT_SHORTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdshortinfo).cast(),
                size,
            )
        };
        // SAFETY: geteuid has no preconditions.
        (read == size && info.pbsi_uid == unsafe { libc::geteuid() }).then_some(info)
    }
}

/// `(pid, parent pid)` of every live process of this user.
#[cfg(target_os = "macos")]
pub fn own_processes() -> Result<Vec<(u32, u32)>, String> {
    Ok(mac::all_pids()?
        .into_iter()
        .filter_map(|pid| Some((pid, mac::own_info(pid)?.pbsi_ppid)))
        .collect())
}

// ------------------------------------------------- other Unix (no lookup)

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
impl Identity {
    pub fn find(&self) -> Result<Vec<u32>, String> {
        Err("this platform cannot identify a process's executable".to_owned())
    }

    pub fn matches(&self, _pid: u32) -> bool {
        false
    }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn own_processes() -> Result<Vec<(u32, u32)>, String> {
    Err("this platform cannot list processes".to_owned())
}

// --------------------------------------------------------------- Windows

/// What a probe of the bundled binary's file says about the Windows lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryLock {
    /// Nothing holds it: the installer can replace it.
    Free,
    /// A process still has it mapped or open: the installer would fail.
    InUse,
    /// The probe could not tell, for example without write access to the
    /// install directory. Not clearance: the caller decides what to do.
    Unknown,
}

/// Windows error codes the probe tells apart. Spelled out so the decision
/// can be tested anywhere.
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_SHARING_VIOLATION: i32 = 32;
const ERROR_LOCK_VIOLATION: i32 = 33;

/// Reads the outcome of opening the binary for exclusive writing.
///
/// A sharing or lock violation means something holds it: a process that
/// still has the image mapped (a running `reind.exe` cannot be opened for
/// writing, whatever the share mode), or a reader such as an antivirus scan
/// that has not let go yet. Access denied says nothing about the lock, only
/// that this user may not write there.
#[cfg_attr(not(windows), allow(dead_code))]
fn classify_lock_probe(result: std::io::Result<()>) -> BinaryLock {
    match result {
        Ok(()) => BinaryLock::Free,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BinaryLock::Free,
        Err(error) => match error.raw_os_error() {
            Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION) => BinaryLock::InUse,
            // No write access: says nothing about the lock.
            Some(ERROR_ACCESS_DENIED) => BinaryLock::Unknown,
            _ => BinaryLock::Unknown,
        },
    }
}

#[cfg(windows)]
pub use self::windows::{ProcessHandle, binary_lock, in_own_session};

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::{Path, PathBuf};

    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
        WaitForSingleObject,
    };

    use super::{BinaryLock, Identity, canonical, classify_lock_probe, windows_path_key};

    /// An open handle to a process. While it is held the pid cannot be
    /// reused, so whatever it was verified as stays true.
    pub struct ProcessHandle(OwnedHandle);

    impl ProcessHandle {
        /// Opens `pid` to watch it and, with `terminate`, to end it.
        pub fn open(pid: u32, terminate: bool) -> Option<Self> {
            let mut access = PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
            if terminate {
                access |= PROCESS_TERMINATE;
            }
            // SAFETY: plain Win32 call; a null result is checked.
            let handle = unsafe { OpenProcess(access, 0, pid) };
            if handle.is_null() {
                return None;
            }
            // SAFETY: a fresh handle this wrapper now owns and closes.
            Some(Self(unsafe { OwnedHandle::from_raw_handle(handle) }))
        }

        fn raw(&self) -> HANDLE {
            self.0.as_raw_handle() as HANDLE
        }

        pub fn has_exited(&self) -> bool {
            // SAFETY: a valid process handle opened with SYNCHRONIZE.
            unsafe { WaitForSingleObject(self.raw(), 0) == WAIT_OBJECT_0 }
        }

        pub fn terminate(&self) -> Result<(), String> {
            // SAFETY: a valid process handle; failure is reported.
            if unsafe { TerminateProcess(self.raw(), 1) } == 0 && !self.has_exited() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            Ok(())
        }

        /// The process's executable, as Windows records it.
        pub fn image_path(&self) -> Option<PathBuf> {
            let mut buffer = vec![0_u16; 32_768];
            let mut length = buffer.len() as u32;
            // SAFETY: `length` is the buffer's size in u16s.
            let ok = unsafe {
                QueryFullProcessImageNameW(
                    self.raw(),
                    PROCESS_NAME_WIN32,
                    buffer.as_mut_ptr(),
                    &mut length,
                )
            };
            (ok != 0).then(|| PathBuf::from(OsString::from_wide(&buffer[..length as usize])))
        }
    }

    fn path_key(path: &Path) -> String {
        windows_path_key(&canonical(path).to_string_lossy())
    }

    fn session_of(pid: u32) -> Option<u32> {
        let mut session = 0_u32;
        // SAFETY: writes one u32.
        (unsafe { ProcessIdToSessionId(pid, &mut session) } != 0).then_some(session)
    }

    /// Whether `pid` runs in this logon session.
    pub fn in_own_session(pid: u32) -> bool {
        // SAFETY: plain Win32 call without arguments.
        let own = session_of(unsafe { GetCurrentProcessId() });
        own.is_some() && session_of(pid) == own
    }

    impl Identity {
        /// Pids of live processes in this logon session running the daemon.
        pub fn find(&self) -> Result<Vec<u32>, String> {
            let names: Vec<String> = self
                .images()
                .iter()
                .filter_map(|image| image.file_name())
                .map(|name| name.to_string_lossy().to_lowercase())
                .collect();
            // SAFETY: plain Win32 call; the handle is checked and closed.
            let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(format!(
                    "could not list processes: {}",
                    std::io::Error::last_os_error()
                ));
            }
            // SAFETY: the snapshot handle is ours to close.
            let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
            let own = unsafe { GetCurrentProcessId() };
            let mut found = Vec::new();
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let raw = snapshot.as_raw_handle() as HANDLE;
            // SAFETY: `entry.dwSize` is set as the API requires.
            let mut more = unsafe { Process32FirstW(raw, &mut entry) } != 0;
            while more {
                let length = entry
                    .szExeFile
                    .iter()
                    .position(|unit| *unit == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe = String::from_utf16_lossy(&entry.szExeFile[..length]).to_lowercase();
                let pid = entry.th32ProcessID;
                if names.contains(&exe) && pid != own && self.matches(pid) {
                    found.push(pid);
                }
                // SAFETY: as above.
                more = unsafe { Process32NextW(raw, &mut entry) } != 0;
            }
            Ok(found)
        }

        /// Whether `pid` is a live process in this logon session running the
        /// daemon. Ending another user's process needs elevation the shell
        /// does not have; the session check keeps it from even trying.
        pub fn matches(&self, pid: u32) -> bool {
            ProcessHandle::open(pid, false).is_some_and(|handle| self.matches_handle(pid, &handle))
        }

        /// Like [`Identity::matches`], on a handle that is already open.
        pub fn matches_handle(&self, pid: u32, handle: &ProcessHandle) -> bool {
            if !in_own_session(pid) || handle.has_exited() {
                return false;
            }
            handle
                .image_path()
                .is_some_and(|path| self.is_image(&path, path_key))
        }
    }

    /// Whether a live process still has `binary` mapped, by opening it for
    /// exclusive writing (see [`classify_lock_probe`]).
    ///
    /// Why this probe and no other: Windows only refuses to *write* or
    /// *delete* a mapped image. Read access, `DELETE` access and renaming
    /// all succeed on a running `reind.exe`, so none of them can tell. Both
    /// write and delete need write rights on the install directory.
    ///
    /// - A per-user install (the NSIS default, under `%LOCALAPPDATA%`) is
    ///   writable by its user, so the answer is definite.
    /// - A per-machine install under Program Files is not writable by a
    ///   standard user: the answer is [`BinaryLock::Unknown`]. The caller
    ///   proceeds then (see `shutdown::stop_for_update` for why).
    pub fn binary_lock(binary: &Path) -> BinaryLock {
        use std::os::windows::fs::OpenOptionsExt;
        classify_lock_probe(
            std::fs::OpenOptions::new()
                .write(true)
                .share_mode(0)
                .open(binary)
                .map(drop),
        )
    }
}

/// Elsewhere a running binary can be replaced, so there is no lock to wait
/// for; the process list alone decides.
#[cfg(not(windows))]
pub fn binary_lock(_binary: &Path) -> BinaryLock {
    BinaryLock::Free
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_binary_moved_aside_by_an_update_still_counts() {
        assert_eq!(
            moved_aside_paths(Path::new(r"C:\rein\reind.exe")),
            vec![
                PathBuf::from(r"C:\rein\reind.old.exe"),
                PathBuf::from(r"C:\rein\reind.failed.exe"),
                PathBuf::from(r"C:\rein\reind.previous.exe"),
            ]
        );
        assert_eq!(
            moved_aside_paths(Path::new("/opt/rein/reind")),
            vec![
                PathBuf::from("/opt/rein/reind.old"),
                PathBuf::from("/opt/rein/reind.failed"),
                PathBuf::from("/opt/rein/reind.previous"),
            ]
        );
        let identity = Identity {
            binary: PathBuf::from("/opt/rein/reind"),
            appimage: None,
        };
        let text = |path: &Path| path.to_string_lossy().into_owned();
        for image in [
            "/opt/rein/reind",
            "/opt/rein/reind.old",
            "/opt/rein/reind.failed",
            "/opt/rein/reind.previous",
        ] {
            assert!(identity.is_image(Path::new(image), text), "{image}");
        }
        for image in [
            "/opt/rein/reind.new",
            "/opt/other/reind.old",
            "/usr/local/bin/reind",
            "/opt/rein/reind.old.old",
        ] {
            assert!(!identity.is_image(Path::new(image), text), "{image}");
        }
        // Windows compares case-insensitively, as `path_key` does.
        let windows = Identity {
            binary: PathBuf::from(r"C:\Users\me\AppData\Local\rein\reind.exe"),
            appimage: None,
        };
        let key = |path: &Path| windows_path_key(&path.to_string_lossy());
        assert!(windows.is_image(
            Path::new(r"\\?\C:\Users\me\AppData\Local\rein\REIND.OLD.EXE"),
            key
        ));
        assert!(!windows.is_image(Path::new(r"C:\Program Files\rein\reind.exe"), key));
    }

    #[test]
    fn a_replaced_binary_still_counts() {
        assert_eq!(
            without_deleted_marker(Path::new("/opt/rein/reind (deleted)")),
            PathBuf::from("/opt/rein/reind")
        );
        assert_eq!(
            without_deleted_marker(Path::new("/opt/rein/reind")),
            PathBuf::from("/opt/rein/reind")
        );
    }

    #[test]
    fn environ_values_are_read_exactly() {
        let environ = b"PATH=/usr/bin\0APPIMAGE_X=no\0APPIMAGE=/home/me/rein.AppImage\0\0";
        assert_eq!(
            environ_value(environ, "APPIMAGE"),
            Some(&b"/home/me/rein.AppImage"[..])
        );
        assert_eq!(environ_value(environ, "APPDIR"), None);
        assert_eq!(environ_value(environ, "PATH"), Some(&b"/usr/bin"[..]));
    }

    #[test]
    fn descendants_reach_grandchildren_and_nothing_else() {
        // 10 is the daemon; 11 a harness, 12 its child in a group of its
        // own; 20 is unrelated; 30 and 31 form a cycle from reused pids.
        let table = [
            (10, 1),
            (11, 10),
            (12, 11),
            (13, 10),
            (20, 1),
            (21, 20),
            (30, 31),
            (31, 30),
            (10, 12),
        ];
        let mut found = descendants(10, &table);
        found.sort_unstable();
        assert_eq!(found, [11, 12, 13]);
        assert!(descendants(20, &table).contains(&21));
        assert_eq!(descendants(99, &table), Vec::<u32>::new());
        let mut cycle = descendants(30, &table);
        cycle.sort_unstable();
        assert_eq!(cycle, [31]);
    }

    #[test]
    fn the_parent_is_read_after_the_command_name() {
        assert_eq!(
            parent_from_stat("1234 (reind) S 1200 1234 1234 0"),
            Some(1200)
        );
        assert_eq!(
            parent_from_stat("77 (a (weird) name) R 76 77 77 0"),
            Some(76),
            "a name with spaces and parentheses"
        );
        assert_eq!(parent_from_stat("garbage"), None);
    }

    #[test]
    fn only_a_sharing_or_lock_violation_means_in_use() {
        use std::io::{Error, ErrorKind};
        assert_eq!(classify_lock_probe(Ok(())), BinaryLock::Free);
        assert_eq!(
            classify_lock_probe(Err(Error::from(ErrorKind::NotFound))),
            BinaryLock::Free
        );
        assert_eq!(
            classify_lock_probe(Err(Error::from_raw_os_error(ERROR_SHARING_VIOLATION))),
            BinaryLock::InUse
        );
        assert_eq!(
            classify_lock_probe(Err(Error::from_raw_os_error(ERROR_LOCK_VIOLATION))),
            BinaryLock::InUse
        );
        // No write access (a per-machine install) is not clearance.
        assert_eq!(
            classify_lock_probe(Err(Error::from_raw_os_error(ERROR_ACCESS_DENIED))),
            BinaryLock::Unknown
        );
        assert_eq!(
            classify_lock_probe(Err(Error::other("anything else"))),
            BinaryLock::Unknown
        );
    }

    #[test]
    fn windows_paths_compare_without_prefix_or_case() {
        assert_eq!(
            windows_path_key("\\\\?\\C:\\Users\\Me\\AppData\\Local\\rein\\reind.exe"),
            windows_path_key("c:/users/me/appdata/local/REIN/REIND.EXE")
        );
        assert_eq!(
            windows_path_key("\\\\?\\UNC\\server\\share\\reind.exe"),
            "\\\\server\\share\\reind.exe"
        );
        assert_ne!(
            windows_path_key("C:\\Program Files\\rein\\reind.exe"),
            windows_path_key("C:\\Users\\me\\.cargo\\bin\\reind.exe")
        );
    }

    #[test]
    fn canonical_resolves_symlinks_and_missing_files() {
        let directory = std::env::temp_dir().join(format!("rein-leftovers-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&directory);
        let real = canonical(&directory);
        assert_eq!(canonical(&directory.join("gone")), real.join("gone"));
        #[cfg(unix)]
        {
            let link = directory.join("link");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&directory, &link).unwrap();
            assert_eq!(canonical(&link.join("gone")), real.join("gone"));
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[cfg(unix)]
    #[test]
    fn an_appimage_leftover_needs_the_same_file_and_the_same_place_in_its_mount() {
        let directory = std::env::temp_dir().join(format!("rein-appimage-{}", std::process::id()));
        std::fs::create_dir_all(directory.join("mount_new/usr/bin")).unwrap();
        let file = directory.join("rein.AppImage");
        std::fs::write(&file, b"").unwrap();
        let binary = canonical(&directory.join("mount_new/usr/bin/reind"));
        let identity =
            appimage_identity(&binary, Some(&file), Some(&directory.join("mount_new"))).unwrap();
        assert_eq!(identity.relative, PathBuf::from("usr/bin/reind"));

        let file_text = file.to_string_lossy();
        let environ = format!("APPIMAGE={file_text}\0APPDIR=/tmp/.mount_old\0");
        let old_exe = Path::new("/tmp/.mount_old/usr/bin/reind");
        assert!(is_appimage_leftover(old_exe, environ.as_bytes(), &identity));
        assert!(
            is_appimage_leftover(
                Path::new("/tmp/.mount_old/usr/bin/reind (deleted)"),
                environ.as_bytes(),
                &identity
            ),
            "the mount can be gone already"
        );
        assert!(
            !is_appimage_leftover(
                Path::new("/tmp/.mount_old/usr/bin/other"),
                environ.as_bytes(),
                &identity
            ),
            "another program in the same mount"
        );
        let other_file = "APPIMAGE=/home/me/other.AppImage\0APPDIR=/tmp/.mount_old\0";
        assert!(
            !is_appimage_leftover(old_exe, other_file.as_bytes(), &identity),
            "another AppImage"
        );
        assert!(
            !is_appimage_leftover(old_exe, b"APPDIR=/tmp/.mount_old\0", &identity),
            "no AppImage at all"
        );
        assert_eq!(
            appimage_identity(&binary, None, Some(&directory)),
            None,
            "not running from an AppImage"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_running_child_is_found_by_its_real_executable_not_its_arguments() {
        // `sleep` from the system, and a process whose arguments merely name it.
        let sleep = canonical(Path::new(if cfg!(target_os = "macos") {
            "/bin/sleep"
        } else {
            "/usr/bin/sleep"
        }));
        if !sleep.exists() {
            return;
        }
        use std::os::unix::process::CommandExt;
        let mut real = std::process::Command::new(&sleep)
            .arg("30")
            .spawn()
            .unwrap();
        // `cat` waiting on stdin, with `argv[0]` set to sleep's path: a
        // command-line match would take it for sleep.
        let mut imposter = std::process::Command::new("cat")
            .arg0(&sleep)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let identity = Identity::for_binary(&sleep);
        assert!(identity.matches(real.id()));
        assert!(!identity.matches(imposter.id()));
        let found = identity.find().unwrap();
        assert!(found.contains(&real.id()));
        assert!(!found.contains(&imposter.id()));
        let _ = real.kill();
        let _ = real.wait();
        let _ = imposter.kill();
        let _ = imposter.wait();
        assert!(!identity.matches(real.id()), "a reaped child is gone");

        let other = Identity::for_binary(Path::new("/nonexistent/reind"));
        assert!(other.find().unwrap().is_empty());
    }
}
