//! "Open in my editor" for Settings → Instructions (ADR-242).
//!
//! The text goes to a private temp file the system's default app for `.md`
//! opens; Apply reads it back. The view can only read and remove files this
//! module made, in its own folder, so the command is no way to read any
//! other file on the computer. The daemon never sees the file: Apply saves
//! the text through the ordinary save, with its revision check.

use std::path::{Path, PathBuf};

use tauri::AppHandle;
use tauri_plugin_opener::OpenerExt;

/// The longest file Apply reads back. A layer is 8 KiB; anything far past
/// that is not instructions.
const READ_LIMIT: u64 = 256 * 1024;
const PREFIX: &str = "instructions-";

/// The person's own cache folder, not the shared temp folder: on Linux
/// `/tmp` is shared, and another user could own the name first.
fn folder() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("rein")
        .join("instructions-edit")
}

fn ensure_folder() -> Result<PathBuf, String> {
    let dir = folder();
    std::fs::create_dir_all(&dir).map_err(|error| format!("could not make the folder: {error}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("could not restrict the folder: {error}"))?;
    }
    Ok(dir)
}

/// The file `path` names, when it is one of ours.
fn ours(path: &str) -> Result<PathBuf, String> {
    let path = Path::new(path);
    let refused = || "that is not a file rein opened for editing".to_owned();
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(refused)?;
    if !name.starts_with(PREFIX) || !name.ends_with(".md") {
        return Err(refused());
    }
    let parent = path.parent().ok_or_else(refused)?;
    let expected = folder().canonicalize().map_err(|_| refused())?;
    if parent.canonicalize().map_err(|_| refused())? != expected {
        return Err(refused());
    }
    let meta = std::fs::symlink_metadata(path).map_err(|_| refused())?;
    if !meta.file_type().is_file() {
        return Err(refused());
    }
    Ok(path.to_path_buf())
}

/// Writes `text` to a new private file and opens it in the default app.
/// Answers the file's path, which Apply and Close name.
#[tauri::command]
pub fn instructions_edit_open(app: AppHandle, text: String) -> Result<String, String> {
    use std::io::Write as _;
    let dir = ensure_folder()?;
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).map_err(|error| format!("no random source: {error}"))?;
    let name: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let path = dir.join(format!("{PREFIX}{name}.md"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .map_err(|error| format!("could not make the file: {error}"))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.flush())
        .map_err(|error| format!("could not write the file: {error}"))?;
    let shown = path.display().to_string();
    app.opener()
        .open_path(shown.clone(), None::<&str>)
        .map_err(|error| format!("could not open your editor: {error}"))?;
    Ok(shown)
}

/// The text of a file [`instructions_edit_open`] made.
#[tauri::command]
pub fn instructions_edit_read(path: String) -> Result<String, String> {
    use std::io::Read as _;
    let path = ours(&path)?;
    let mut text = String::new();
    std::fs::File::open(&path)
        .map_err(|error| format!("could not read the file: {error}"))?
        .take(READ_LIMIT)
        .read_to_string(&mut text)
        .map_err(|error| format!("could not read the file: {error}"))?;
    Ok(text)
}

/// Removes a file [`instructions_edit_open`] made.
#[tauri::command]
pub fn instructions_edit_close(path: String) -> Result<(), String> {
    let path = ours(&path)?;
    std::fs::remove_file(path).map_err(|error| format!("could not remove the file: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_this_module_made_can_be_read() {
        assert!(ours("/etc/passwd").is_err());
        let dir = ensure_folder().unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        assert!(ours(&outside.path().display().to_string()).is_err());
        let file = tempfile::Builder::new()
            .prefix(PREFIX)
            .suffix(".md")
            .tempfile_in(&dir)
            .unwrap();
        std::fs::write(file.path(), "Use pnpm.").unwrap();
        let path = file.path().display().to_string();
        assert_eq!(instructions_edit_read(path.clone()).unwrap(), "Use pnpm.");
        assert!(ours(&format!("{}/../x", dir.display())).is_err());
    }
}
