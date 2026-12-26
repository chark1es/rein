//! The pages agents showed in threads (ADR-277).
//!
//! One file per page in `<data dir>/html-pages`, named by a random id. A page
//! is never changed. The transcript keeps only its `ui://rein/html/<id>`
//! name, so the oldest pages can go without touching a thread: their place
//! then says the page is no longer kept.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use super::document::MAX_HTML_BYTES;

/// The start of every page's resource name.
pub const PAGE_URI: &str = "ui://rein/html/";

/// The folder in the daemon's data folder.
const FOLDER: &str = "html-pages";

/// How much the folder may hold before the oldest pages go.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Pages.
    pub pages: usize,
    /// Bytes over all of them.
    pub bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            pages: 1000,
            bytes: 256 * 1024 * 1024,
        }
    }
}

/// Pages on disk. Its methods block.
pub struct PageStore {
    folder: PathBuf,
    limits: Limits,
    /// Held while a page is written and old ones are removed.
    writing: Mutex<()>,
}

impl PageStore {
    /// The store in `data_dir`. Nothing is created until a page is saved.
    pub fn new(data_dir: &Path, limits: Limits) -> Self {
        Self {
            folder: data_dir.join(FOLDER),
            limits,
            writing: Mutex::new(()),
        }
    }

    /// Saves `html` and returns its resource name.
    pub fn save(&self, html: &str) -> io::Result<String> {
        let _writing = self
            .writing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::fs::create_dir_all(&self.folder)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.folder, std::fs::Permissions::from_mode(0o700))?;
        }
        let id = hex::encode(rand::random::<[u8; 16]>());
        crate::text_generation::write_atomic(&self.file(&id), html.as_bytes())?;
        if let Err(error) = self.prune(&id) {
            tracing::warn!(%error, "old HTML pages were not removed");
        }
        Ok(format!("{PAGE_URI}{id}"))
    }

    /// The page called `uri`, or `None` when it is not one or is gone.
    pub fn read(&self, uri: &str) -> io::Result<Option<String>> {
        let Some(id) = page_id(uri) else {
            return Ok(None);
        };
        let file = match std::fs::File::open(self.file(id)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        // Taking a secret out can make a page a little longer than it was.
        let mut html = String::new();
        file.take(2 * MAX_HTML_BYTES as u64)
            .read_to_string(&mut html)?;
        Ok(Some(html))
    }

    fn file(&self, id: &str) -> PathBuf {
        self.folder.join(format!("{id}.html"))
    }

    /// Removes the oldest pages past the limits, never `newest`.
    fn prune(&self, newest: &str) -> io::Result<()> {
        let mut pages: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        for entry in std::fs::read_dir(&self.folder)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "html") {
                continue;
            }
            let meta = entry.metadata()?;
            pages.push((meta.modified()?, meta.len(), path));
        }
        // Newest first; the page just saved counts first whatever its clock.
        let kept = self.file(newest);
        pages.sort_by_key(|page| std::cmp::Reverse((page.2 == kept, page.0)));
        let mut bytes = 0;
        for (index, (_, size, path)) in pages.iter().enumerate() {
            bytes += size;
            if index > 0 && (index >= self.limits.pages || bytes > self.limits.bytes) {
                std::fs::remove_file(path)?;
            }
        }
        Ok(())
    }
}

/// The id in a page's resource name: 32 lowercase hex digits, so it can never
/// name another file.
fn page_id(uri: &str) -> Option<&str> {
    uri.strip_prefix(PAGE_URI).filter(|id| {
        id.len() == 32
            && id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_reads_back_by_its_name_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = PageStore::new(dir.path(), Limits::default());
        let uri = store.save("<p>é</p>").unwrap();
        assert_eq!(store.read(&uri).unwrap().as_deref(), Some("<p>é</p>"));
        assert_ne!(store.save("<p>é</p>").unwrap(), uri);
        std::fs::write(dir.path().join("secret.html"), "no").unwrap();
        for other in [
            "ui://rein/html/../secret",
            "ui://rein/html/",
            "ui://other/html/00000000000000000000000000000000",
            "ui://rein/html/00000000000000000000000000000000",
        ] {
            assert_eq!(store.read(other).unwrap(), None, "{other}");
        }
    }

    #[test]
    fn the_oldest_pages_go_first_and_the_new_one_stays() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            pages: 2,
            bytes: 10,
        };
        let store = PageStore::new(dir.path(), limits);
        let mut saved = Vec::new();
        for (age, html) in [(30, "one"), (20, "two"), (10, "three")] {
            let uri = store.save(html).unwrap();
            let id = page_id(&uri).unwrap();
            let file = std::fs::File::options()
                .write(true)
                .open(store.file(id))
                .unwrap();
            file.set_modified(SystemTime::now() - std::time::Duration::from_secs(age))
                .unwrap();
            saved.push(uri);
        }
        assert_eq!(store.read(&saved[0]).unwrap(), None);
        assert!(store.read(&saved[1]).unwrap().is_some());
        // Larger than everything the folder may hold: it stays, alone.
        let big = store.save("a page of more than ten bytes").unwrap();
        assert!(store.read(&big).unwrap().is_some());
        assert_eq!(store.read(&saved[1]).unwrap(), None);
        assert_eq!(store.read(&saved[2]).unwrap(), None);
    }
}
