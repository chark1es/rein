//! Ordinary directories need no target lookup. Give links and Git badges
//! separate budgets so even several stalled mounts cannot hide siblings.
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use rein_protocol::DirectoryEntry;
use tokio::sync::Semaphore;

use super::MAX_ENTRIES;

static LINKS: Semaphore = Semaphore::const_new(4);
static BADGES: Semaphore = Semaphore::const_new(4);

/// Hold the permit in the worker even after the caller stops listening.
/// Do not queue more work when all workers are in the kernel.
fn probe(
    slots: &'static Semaphore,
    mut paths: Vec<PathBuf>,
    test: fn(&Path) -> bool,
    budget: Duration,
) -> Vec<PathBuf> {
    let deadline = Instant::now() + budget;
    let count = paths.len().min(4);
    paths.reverse();
    let queue = Arc::new(Mutex::new(paths));
    let (send, receive) = mpsc::channel();
    let permission = crate::server::current_permission();
    for _ in 0..count {
        let Ok(slot) = slots.try_acquire() else { break };
        let queue = queue.clone();
        let send = send.clone();
        let permission = permission.clone();
        let _ = std::thread::Builder::new()
            .name("rein-folder".into())
            .spawn(move || {
                let _slot = slot;
                while Instant::now() < deadline {
                    let Some(path) = queue.lock().unwrap_or_else(|e| e.into_inner()).pop() else {
                        break;
                    };
                    if permission.as_ref().is_some_and(|p| p.check().is_err()) {
                        break;
                    }
                    if test(&path) && send.send(path).is_err() {
                        break;
                    }
                }
            });
    }
    drop(send);
    let mut found = Vec::new();
    while let Ok(path) = receive.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        found.push(path);
    }
    queue.lock().unwrap_or_else(|e| e.into_inner()).clear();
    found
}

fn numeric(mut a: &[u8], mut b: &[u8]) -> Ordering {
    while let (Some(x), Some(y)) = (a.first(), b.first()) {
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let digits = |s: &[u8]| s.iter().take_while(|c| c.is_ascii_digit()).count();
            let (left, right) = (digits(a), digits(b));
            let zeros = |s: &[u8]| s.iter().take_while(|c| **c == b'0').count();
            let (x, y) = (&a[zeros(&a[..left])..left], &b[zeros(&b[..right])..right]);
            let order = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
            if !order.is_eq() {
                return order;
            }
            (a, b) = (&a[left..], &b[right..]);
        } else if x != y {
            return x.cmp(y);
        } else {
            (a, b) = (&a[1..], &b[1..]);
        }
    }
    a.len().cmp(&b.len())
}

pub(super) fn entries(root: &Path, reader: std::fs::ReadDir) -> (Vec<DirectoryEntry>, bool) {
    let mut folders = Vec::new();
    let mut links = Vec::new();
    for entry in reader.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            links.push(entry.path());
        } else if kind.is_dir() {
            folders.push((name.to_lowercase(), name));
        }
    }
    for path in probe(&LINKS, links, Path::is_dir, Duration::from_millis(160)) {
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            folders.push((name.to_lowercase(), name.to_owned()));
        }
    }
    folders.sort_unstable_by(|(a, x), (b, y)| {
        numeric(a.as_bytes(), b.as_bytes()).then_with(|| x.cmp(y))
    });
    folders.truncate(MAX_ENTRIES);
    let paths = std::iter::once(root.to_owned())
        .chain(folders.iter().map(|(_, name)| root.join(name)))
        .collect();
    let badges: std::collections::HashSet<_> = probe(
        &BADGES,
        paths,
        |p| p.join(".git").exists(),
        Duration::from_millis(160),
    )
    .into_iter()
    .collect();
    let entries = folders
        .into_iter()
        .map(|(_, name)| {
            let path = root.join(&name);
            DirectoryEntry {
                git: badges.contains(&path),
                name,
                path: path.display().to_string(),
            }
        })
        .collect();
    (entries, badges.contains(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_order_precedes_the_picker_limit() {
        let dir = tempfile::tempdir().unwrap();
        for i in 1000..1600 {
            std::fs::create_dir(dir.path().join(format!("app{i}"))).unwrap();
        }
        for name in ["app1", "app2", "app02", "app10"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        let (found, _) = entries(dir.path(), std::fs::read_dir(dir.path()).unwrap());
        assert_eq!(found.len(), MAX_ENTRIES);
        assert_eq!(
            found[..4]
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            ["app1", "app02", "app2", "app10"]
        );
        assert!(numeric(b"app999999999999999999999", b"app1000000000000000000000").is_lt());
    }

    #[test]
    fn a_late_target_does_not_hold_up_another_or_free_its_permit() {
        static SLOTS: Semaphore = Semaphore::const_new(2);
        static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let got = probe(
            &SLOTS,
            vec!["late".into(), "ok".into()],
            |path| {
                if path == Path::new("late") {
                    while !STOP.load(std::sync::atomic::Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                true
            },
            Duration::from_millis(200),
        );
        let free = SLOTS.available_permits();
        STOP.store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(got, [PathBuf::from("ok")]);
        assert_eq!(free, 1);
    }
}
