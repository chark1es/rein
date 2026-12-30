//! Shared comparison picker snapshots. The legacy call still reads all refs.
use std::sync::Arc;
use std::time::Duration;

use super::{
    Coalescer, FsBranchList, FsError, FsService, PICKERS, PickerRoot, check_permission, git_diff,
    picker_job,
};

pub(super) type Snapshots = Arc<Coalescer<PickerRoot, Result<Arc<Snapshot>, FsError>>>;

pub(super) fn snapshots() -> Snapshots {
    Arc::new(Coalescer::with_reusable(
        Duration::from_secs(30),
        3,
        Result::is_ok,
    ))
}

pub(super) struct Snapshot {
    id: uuid::Uuid,
    refs: FsBranchList,
    folded: Vec<String>,
}

impl Snapshot {
    fn new(mut refs: FsBranchList) -> Self {
        refs.branches.retain(|name| git_diff::valid_base_name(name));
        let folded = refs
            .branches
            .iter()
            .map(|name| name.to_lowercase())
            .collect();
        Self {
            id: uuid::Uuid::now_v7(),
            refs,
            folded,
        }
    }

    fn page(&self, query: &str, limit: u32, cursor: Option<&str>) -> Result<FsBranchList, FsError> {
        let query = query.to_lowercase();
        let token = |start: usize| {
            let mut hash = blake3::Hasher::new();
            hash.update(self.id.as_bytes());
            hash.update(&start.to_le_bytes());
            hash.update(query.as_bytes());
            format!("{start}-{}", hash.finalize().to_hex())
        };
        let start = if let Some(cursor) = cursor {
            cursor
                .split_once('-')
                .and_then(|(n, _)| n.parse::<usize>().ok())
                .filter(|n| *n < self.folded.len() && token(*n) == cursor)
                .ok_or_else(|| {
                    FsError::Conflict(
                        "The branch list changed. Start again on the first page.".into(),
                    )
                })?
        } else {
            0
        };
        let limit = limit.clamp(1, 200) as usize;
        let mut matches = self
            .folded
            .iter()
            .enumerate()
            .skip(start)
            .filter(|(_, name)| name.contains(query.as_str()))
            .map(|(index, _)| index);
        let branches = matches
            .by_ref()
            .take(limit)
            .map(|i| self.refs.branches[i].clone())
            .collect();
        Ok(FsBranchList {
            branches,
            default_base: self.refs.default_base.clone(),
            current: self.refs.current.clone(),
            next_cursor: matches.next().map(token),
        })
    }
}

impl FsService {
    pub(crate) async fn branch_page(
        self: &Arc<Self>,
        workspace: String,
        query: Option<String>,
        limit: Option<u32>,
        cursor: Option<String>,
    ) -> Result<FsBranchList, FsError> {
        if query.as_ref().is_some_and(|q| q.len() > 1024)
            || cursor.as_ref().is_some_and(|c| c.len() > 128)
        {
            return Err(FsError::Invalid("Branch query or cursor too long.".into()));
        }
        let root = self.picker_root(workspace.clone()).await?;
        let result = if query.is_none() && limit.is_none() && cursor.is_none() {
            let target = root.clone();
            picker_job(&PICKERS, move || {
                target.check()?;
                git_diff::branches(&target.path)
            })
            .await?
        } else {
            let target = root.clone();
            let permission = crate::server::current_permission();
            let snapshot = self
                .branch_lists
                .get(root.clone(), move || {
                    let root = target.clone();
                    let permission = permission.clone();
                    crate::server::checked_task(permission, async move {
                        picker_job(&PICKERS, move || {
                            root.check()?;
                            check_permission()?;
                            let refs = git_diff::branch_list(&root.path, true)?;
                            check_permission()?;
                            root.check()?;
                            Ok(Arc::new(Snapshot::new(refs)))
                        })
                        .await
                    })
                })
                .await?;
            check_permission()?;
            picker_job(&PICKERS, move || {
                snapshot.page(
                    query.as_deref().unwrap_or_default(),
                    limit.unwrap_or(100),
                    cursor.as_deref(),
                )
            })
            .await?
        };
        self.check_picker(workspace, &root).await?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_before_paging_and_bind_the_cursor_to_the_snapshot_and_filter() {
        let refs = FsBranchList {
            branches: (0..20_000).map(|i| format!("topic/{i:05}")).collect(),
            default_base: Some("main".into()),
            current: Some("topic/19999".into()),
            next_cursor: None,
        };
        let snapshot = Snapshot::new(refs.clone());
        let first = snapshot.page("", 1000, None).unwrap();
        assert_eq!(first.branches.len(), 200);
        assert_eq!(first.current, refs.current);
        assert_eq!(first.default_base, refs.default_base);
        let cursor = first.next_cursor.as_deref().unwrap();
        assert_eq!(
            snapshot.page("", 1, Some(cursor)).unwrap().branches,
            ["topic/00200"]
        );
        assert!(snapshot.page("other", 1, Some(cursor)).is_err());
        assert!(Snapshot::new(refs).page("", 1, Some(cursor)).is_err());
        let last = snapshot.page("TOPIC/19999", 1, None).unwrap();
        assert_eq!(last.branches, ["topic/19999"]);
        assert_eq!(last.next_cursor, None);
    }
}
