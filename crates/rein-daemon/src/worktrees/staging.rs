//! Last-resort inspection of staging after a failed commit. These files
//! are never installed automatically and are separate for each Git index.
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const KEEP: usize = 3;
const AGE: Duration = Duration::from_secs(28 * 24 * 60 * 60);

pub(super) fn sweep(root: &Path) {
    let Ok(dirs) = std::fs::read_dir(root) else {
        return;
    };
    for dir in dirs.flatten() {
        let name = dir.file_name();
        if name.len() == 64
            && name.as_encoded_bytes().iter().all(u8::is_ascii_hexdigit)
            && dir.file_type().is_ok_and(|ty| ty.is_dir())
        {
            prune(&dir.path(), SystemTime::now());
        }
    }
}

fn prune(dir: &Path, now: SystemTime) {
    let Ok(files) = std::fs::read_dir(dir) else {
        return;
    };
    let mut backups = Vec::new();
    for entry in files {
        let Ok(file) = entry else {
            return;
        };
        if !file.file_type().is_ok_and(|ty| ty.is_file()) {
            continue;
        }
        let path = file.path();
        if path.extension().is_some_and(|ext| ext == "index")
            && path.file_stem().is_some_and(|s| {
                s.len() == 32 && s.as_encoded_bytes().iter().all(u8::is_ascii_hexdigit)
            })
        {
            let Ok(modified) = file.metadata().and_then(|meta| meta.modified()) else {
                return;
            };
            backups.push((modified, path));
        }
    }
    backups.sort_unstable();
    for (n, (modified, path)) in backups.into_iter().rev().enumerate() {
        if n >= KEEP || now.duration_since(modified).is_ok_and(|age| age > AGE) {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub(crate) fn save(root: &Path, index: &Path, original: &Path) -> std::io::Result<PathBuf> {
    let key = blake3::hash(index.as_os_str().as_encoded_bytes()).to_hex();
    let dir = root.join(key.as_str());
    std::fs::create_dir_all(&dir)?;
    if !std::fs::symlink_metadata(&dir)?.is_dir() {
        return Err(std::io::Error::other("invalid recovery folder"));
    }
    let file = dir.join(format!("{}.index", uuid::Uuid::now_v7().simple()));
    let mut options = std::fs::File::options();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut source = std::fs::File::open(original)?;
    let mut out = options.write(true).create_new(true).open(&file)?;
    if let Err(error) = std::io::copy(&mut source, &mut out).and_then(|_| out.sync_all()) {
        drop(out);
        let _ = std::fs::remove_file(&file);
        return Err(error);
    }
    drop(out);
    prune(&dir, SystemTime::now());
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retention_is_per_index_and_ignores_other_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("backups");
        let old = temp.path().join("index");
        std::fs::write(&old, "original").unwrap();
        let other = save(&root, Path::new("other"), &old).unwrap();
        let mut files = Vec::new();
        for _ in 0..5 {
            files.push(save(&root, &old, &old).unwrap());
        }
        assert_eq!(files.iter().filter(|p| p.exists()).count(), KEEP);
        let dir = files[0].parent().unwrap();
        let notes = dir.join("notes.index");
        std::fs::write(&notes, "keep").unwrap();
        prune(dir, SystemTime::now() + AGE + Duration::from_secs(1));
        assert!(notes.exists() && other.exists());
        assert!(files.iter().all(|p| !p.exists()));
    }
}
