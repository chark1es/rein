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
        // The draft's own id, never a relay revision (final council round
        // 2, A4).
        draft_rev: Some(draft.draft_id),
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
            let instructions = &conn.state.instructions;
            // The person chose between one draft and one revision in use:
            // both are named, or nothing is saved (an app that names neither
            // compares again). The store checks both, saves and forgets that
            // draft in one write transaction, so a pull, a discard or a draft
            // kept meanwhile answers stale (final council round 2, A4).
            let (Some(base_revision), Some(draft_id)) = (base_revision, draft_rev) else {
                return Ok(ResponseBody::InstructionPut {
                    outcome: InstructionPutOutcome::Stale {
                        current: instructions.get(&layer).await?,
                    },
                });
            };
            let Some(draft) = vault
                .store()
                .vault_draft(&id)
                .await
                .map_err(internal)?
                .filter(|draft| draft.draft_id == draft_id)
            else {
                return Ok(ResponseBody::InstructionPut {
                    outcome: InstructionPutOutcome::Stale {
                        current: instructions.get(&layer).await?,
                    },
                });
            };
            // Saved through the editor's own path (cleaning, size, secret
            // checks); the save then syncs as the next revision.
            let outcome = instructions
                .put_draft(
                    &layer,
                    &draft.body,
                    Some(draft.inherit_global),
                    base_revision,
                    draft_id,
                )
                .await?;
            if matches!(outcome, InstructionPutOutcome::Saved { .. }) {
                vault.sync_soon();
            }
            Ok(ResponseBody::InstructionPut { outcome })
        }
        VaultRequest::DiscardDraft {
            layer,
            base_revision,
            draft_rev,
        } => {
            let id = layer_id(conn, &layer).await?;
            // Only the draft shown, and only while the layer is still the
            // revision it was compared with: otherwise nothing is forgotten
            // and the dialog compares again (final council round 2, A4).
            if let (Some(draft_id), Some(head)) = (draft_rev, base_revision) {
                vault
                    .store()
                    .vault_discard_draft(&id, draft_id, head)
                    .await
                    .map_err(internal)?;
            }
            // What is kept now: nothing, or the draft still to decide on.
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
