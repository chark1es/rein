//! Vault sync (ADR-249): Settings → Sync, "Copy my memory into this
//! account", and an instruction layer's conflicted draft ("Use mine",
//! "Keep theirs"). Reading needs view scope; anything that changes data
//! needs the same scope as a setting.

use rein_protocol::vault_status::{VaultDraft, VaultRequest};
use rein_protocol::{
    ClientRequest, InstructionLayerRef, InstructionPutOutcome, ProtoError, ProtoErrorCode,
    ResponseBody,
};
use tokio::task::JoinHandle;

use crate::server::Connection;

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::Vault { .. })
}

fn internal(error: rein_memory::MemoryError) -> ProtoError {
    ProtoError::plain(ProtoErrorCode::Internal, error.to_string())
}

/// What the apps see of a kept draft.
fn draft_view(
    vault: &crate::vault::VaultService,
    draft: rein_memory::vault::LayerDraft,
) -> VaultDraft {
    VaultDraft {
        from_computer: vault.computer_name(&draft.from_device),
        body: draft.body,
        inherit_global: draft.inherit_global,
        at: chrono::DateTime::parse_from_rfc3339(&draft.at)
            .map(|at| at.with_timezone(&chrono::Utc))
            .unwrap_or_else(|_| chrono::Utc::now()),
        draft_rev: Some(draft.base_rev),
    }
}

/// The stored id of the layer a request names.
async fn layer_id(conn: &Connection, layer: &InstructionLayerRef) -> Result<String, ProtoError> {
    match layer {
        InstructionLayerRef::Global => Ok("global".to_owned()),
        InstructionLayerRef::Project { project_id } => Ok(format!("project:{}", project_id.trim())),
        InstructionLayerRef::Workspace { workspace_path } => conn
            .state
            .instructions
            .project_for(workspace_path)
            .await
            .map(|identity| format!("project:{}", identity.key))
            .ok_or_else(|| {
                ProtoError::plain(
                    ProtoErrorCode::NotFound,
                    "rein could not tell which project that folder belongs to",
                )
            }),
    }
}

/// Handles one vault request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let ClientRequest::Vault { request } = request else {
        return Err(crate::server::not_implemented(&request));
    };
    let vault = &conn.state.vault;
    match request {
        VaultRequest::Status => Ok(ResponseBody::VaultStatus {
            status: vault.status().await,
        }),
        VaultRequest::SyncNow => {
            vault.sync_soon();
            Ok(ResponseBody::VaultStatus {
                status: vault.status().await,
            })
        }
        VaultRequest::CopyIntoAccount => {
            vault
                .copy_into_account()
                .await
                .map_err(|message| ProtoError::plain(ProtoErrorCode::Conflict, message))?;
            Ok(ResponseBody::VaultStatus {
                status: vault.status().await,
            })
        }
        VaultRequest::Draft { layer } => {
            let id = layer_id(conn, &layer).await?;
            let draft = vault.store().vault_draft(&id).await.map_err(internal)?;
            Ok(ResponseBody::VaultDraft {
                draft: draft.map(|draft| draft_view(vault, draft)),
            })
        }
        VaultRequest::UseDraft {
            layer,
            base_revision,
            draft_rev,
        } => {
            let id = layer_id(conn, &layer).await?;
            let Some(draft) = vault.store().vault_draft(&id).await.map_err(internal)? else {
                return Err(ProtoError::plain(
                    ProtoErrorCode::NotFound,
                    "there is no kept draft of these instructions any more",
                ));
            };
            // Saved through the editor's own path (cleaning, size, secret
            // checks) on the revision in use now; the save then syncs as the
            // next revision.
            let instructions = &conn.state.instructions;
            let current = instructions.get(&layer).await?;
            // The person chose between this draft and this revision: a draft
            // a later pull kept instead, or a layer that moved on since, is
            // not that choice. Nothing is saved; the dialog compares again.
            if draft_rev.is_some_and(|rev| rev != draft.base_rev)
                || base_revision.is_some_and(|rev| rev != current.revision)
            {
                return Ok(ResponseBody::InstructionPut {
                    outcome: InstructionPutOutcome::Stale { current },
                });
            }
            // The save itself is guarded by the revision compared (the
            // store's own check), so a pull between this read and the write
            // answers stale too.
            let outcome = instructions
                .put(
                    &layer,
                    &draft.body,
                    Some(draft.inherit_global),
                    base_revision.unwrap_or(current.revision),
                    "person",
                )
                .await?;
            if matches!(outcome, InstructionPutOutcome::Saved { .. }) {
                // Only the draft that was used: one a pull kept meanwhile
                // stays for the person to see.
                vault
                    .store()
                    .vault_drop_draft_at(&id, draft.base_rev)
                    .await
                    .map_err(internal)?;
                vault.sync_soon();
            }
            Ok(ResponseBody::InstructionPut { outcome })
        }
        VaultRequest::DiscardDraft { layer, draft_rev } => {
            let id = layer_id(conn, &layer).await?;
            match draft_rev {
                // Only the draft shown: one a later pull kept stays.
                Some(rev) => {
                    vault
                        .store()
                        .vault_drop_draft_at(&id, rev)
                        .await
                        .map_err(internal)?;
                }
                None => vault
                    .store()
                    .vault_drop_draft(&id)
                    .await
                    .map_err(internal)?,
            }
            // What is kept now: nothing, or a draft that arrived meanwhile.
            let draft = vault.store().vault_draft(&id).await.map_err(internal)?;
            Ok(ResponseBody::VaultDraft {
                draft: draft.map(|draft| draft_view(vault, draft)),
            })
        }
        VaultRequest::DismissNotices { through } => {
            vault
                .store()
                .vault_clear_notices(through)
                .await
                .map_err(internal)?;
            Ok(ResponseBody::VaultStatus {
                status: vault.status().await,
            })
        }
    }
}

/// The vault publishes no transient events: Settings → Sync reads the
/// status when it opens and after an action.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
