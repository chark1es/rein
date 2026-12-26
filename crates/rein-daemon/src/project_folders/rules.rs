//! Which folders a project may list, checked on disk.
//!
//! A listed folder is one agents can reach, so a list never holds a folder
//! that would hand over more than a project: the whole disk, a home folder,
//! rein's own data, or the chats. Paths are kept canonical, and one that no
//! longer resolves to itself (a link was put in its place) stops counting.

use std::path::{Path, PathBuf};

use rein_protocol::{
    PROJECT_FOLDER_NAME_MAX, PROJECT_FOLDERS_MAX, ProjectFolderAccess, ProjectFolderInput,
    ProtoError, ProtoErrorCode,
};

use super::StoredFolder;

/// Where the project is, and the folders of this computer no project may take.
pub(super) struct Place {
    pub project: PathBuf,
    pub home: PathBuf,
    pub data_dir: PathBuf,
    pub chats: PathBuf,
}

fn invalid(message: impl Into<String>, hint: &str) -> ProtoError {
    ProtoError::new(ProtoErrorCode::InvalidRequest, message, hint)
}

/// `path` with every link resolved, without the `\\?\` prefix Windows adds.
pub(super) fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path).map(crate::service::strip_verbatim_prefix)
}

/// The saved folder, if it is still the one that was saved.
pub(super) fn still_there(saved: &str) -> Result<PathBuf, &'static str> {
    let path = PathBuf::from(saved);
    match canonical(&path) {
        Ok(now) if now != path => Err("now points somewhere else"),
        Ok(now) if now.is_dir() => Ok(now),
        _ => Err("is not there any more"),
    }
}

pub(super) fn is_repository(path: &Path) -> bool {
    path.join(".git").exists()
}

/// Checks a whole new list against the one it replaces.
pub(super) fn check(
    place: &Place,
    current: &[StoredFolder],
    inputs: Vec<ProjectFolderInput>,
) -> Result<Vec<StoredFolder>, ProtoError> {
    if inputs.len() > PROJECT_FOLDERS_MAX {
        return Err(invalid(
            format!("a project can have at most {PROJECT_FOLDERS_MAX} other folders"),
            "Remove one you no longer need first.",
        ));
    }
    let mut folders: Vec<StoredFolder> = Vec::with_capacity(inputs.len());
    for input in inputs {
        let kept = match &input.id {
            Some(id) => Some(
                current
                    .iter()
                    .find(|folder| folder.id == *id)
                    .filter(|_| !folders.iter().any(|folder| folder.id == *id))
                    .ok_or_else(|| {
                        invalid(
                            "one of these folders is not in the project's list",
                            "Look at the current list, then make the change again.",
                        )
                    })?,
            ),
            None => None,
        };
        // A folder on a drive that is unplugged now is kept as it was, so the
        // rest of the list can still be changed.
        let path = match kept.filter(|folder| folder.path == input.path) {
            Some(folder) => PathBuf::from(&folder.path),
            None => resolve(place, &input.path)?,
        };
        let shown = path.display().to_string();
        refuse_broad(place, &path)?;
        if input.access == ProjectFolderAccess::ReadOnly && has_pattern_characters(&shown) {
            return Err(invalid(
                format!(
                    "{shown} can't be read only: its path has a character rules use as a pattern"
                ),
                "Rename the folder, or let agents change it.",
            ));
        }
        if let Some(other) = folders
            .iter()
            .find(|folder| overlaps(Path::new(&folder.path), &path))
        {
            return Err(invalid(
                format!("{shown} overlaps {}", other.path),
                "List each folder once, and never a folder inside another one.",
            ));
        }
        let name = input
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map_or_else(
                || {
                    path.file_name()
                        .map_or_else(|| shown.clone(), |name| name.to_string_lossy().into_owned())
                },
                str::to_owned,
            );
        if name.chars().count() > PROJECT_FOLDER_NAME_MAX || name.chars().any(char::is_control) {
            return Err(invalid(
                format!(
                    "a folder's name is one line of at most {PROJECT_FOLDER_NAME_MAX} characters"
                ),
                "Type a shorter name.",
            ));
        }
        folders.push(StoredFolder {
            id: kept.map_or_else(
                || format!("pfd_{}", uuid::Uuid::now_v7().simple()),
                |folder| folder.id.clone(),
            ),
            path: shown,
            name,
            access: input.access,
            included: input.included,
        });
    }
    Ok(folders)
}

/// The existing folder a typed path names.
fn resolve(place: &Place, typed: &str) -> Result<PathBuf, ProtoError> {
    let typed = typed.trim();
    let expanded = match typed.strip_prefix('~') {
        Some("") => place.home.clone(),
        Some(rest) if rest.starts_with('/') => place.home.join(&rest[1..]),
        _ => PathBuf::from(typed),
    };
    if !expanded.is_absolute() {
        return Err(invalid(
            format!("{typed} is not an absolute path"),
            "Start the path with / or ~.",
        ));
    }
    let path = canonical(&expanded)
        .ok()
        .filter(|path| path.is_dir())
        .ok_or_else(|| {
            invalid(
                format!("{} is not a folder", expanded.display()),
                "Pick an existing folder on this computer.",
            )
        })?;
    // The path is stored as text and told to the agent on one line.
    match path.to_str() {
        Some(text) if !text.chars().any(char::is_control) => Ok(path),
        _ => Err(invalid(
            format!("{} has a name rein can't store", path.display()),
            "Rename the folder first.",
        )),
    }
}

/// Refuses a folder that holds more than a project, or holds the project.
fn refuse_broad(place: &Place, path: &Path) -> Result<(), ProtoError> {
    let real = |path: &Path| canonical(path).unwrap_or_else(|_| path.to_path_buf());
    if overlaps(&real(&place.project), path) {
        return Err(invalid(
            format!("{} overlaps the project's own folder", path.display()),
            "The project's folder always takes part. List only folders outside it.",
        ));
    }
    if path.parent().is_none() || real(&place.home).starts_with(path) {
        return Err(invalid(
            format!("{} is too broad for a project folder", path.display()),
            "Pick the folder the work is in.",
        ));
    }
    if overlaps(&real(&place.data_dir), path) || overlaps(&real(&place.chats), path) {
        return Err(invalid(
            format!("{} holds rein's own files", path.display()),
            "Pick a folder outside rein's data and chats.",
        ));
    }
    Ok(())
}

/// Whether one folder is, or is inside, the other.
fn overlaps(one: &Path, other: &Path) -> bool {
    one.starts_with(other) || other.starts_with(one)
}

/// Characters a permission rule reads as a pattern, so a read-only rule for
/// the path could miss it.
fn has_pattern_characters(path: &str) -> bool {
    path.contains(['*', '?', '[', ']', '{', '}', '(', ')', '!'])
        || (!cfg!(windows) && path.contains('\\'))
}
