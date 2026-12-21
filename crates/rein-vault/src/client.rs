//! The typed client for rein-connect's `/v1/vault/*` routes.
//!
//! The daemon owns authentication (rein tokens and DPoP proofs); it supplies
//! a [`VaultTransport`] that sends one authorized request, and this client
//! builds the bodies and reads the answers. A refusal because the vault
//! switch is off or moved reads as [`ClientError::Off`].

use async_trait::async_trait;
use rein_protocol::vault_sync::{
    VAULT_SYNC_OFF, VAULT_SYNC_REVISION_HEADER, VaultEpochChange, VaultGenesis, VaultKeyClaim,
    VaultPull, VaultPullResponse, VaultPush, VaultPushResponse, VaultRecord, VaultSwitchResponse,
    VaultWrap, VaultWrapsPut, VaultWrapsPutResponse, VaultWrapsResponse,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// An HTTP method the vault routes use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// `GET`.
    Get,
    /// `POST`.
    Post,
    /// `PUT`.
    Put,
}

impl Method {
    /// The method's name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
        }
    }
}

/// One request to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultRequest {
    /// The method.
    pub method: Method,
    /// The path, from `/v1`.
    pub path: &'static str,
    /// A JSON body.
    pub body: Option<Vec<u8>>,
    /// Extra headers.
    pub headers: Vec<(&'static str, String)>,
}

/// An answer: status and body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultResponse {
    /// HTTP status.
    pub status: u16,
    /// The body.
    pub body: Vec<u8>,
}

/// Sends one authorized request to rein-connect.
#[async_trait]
pub trait VaultTransport: Send + Sync {
    /// Sends `request` and returns the answer, or why it never arrived.
    async fn send(&self, request: VaultRequest) -> Result<VaultResponse, ClientError>;
}

/// Why a vault call failed.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ClientError {
    /// The account's vault switch is off, or moved since it was read.
    #[error("vault sync is off for this account")]
    Off,
    /// rein-connect could not be reached.
    #[error("rein-connect could not be reached: {0}")]
    Unreachable(String),
    /// rein-connect refused the call.
    #[error("rein-connect refused the vault call ({status} {code}): {message}")]
    Refused {
        /// HTTP status.
        status: u16,
        /// The error code.
        code: String,
        /// Its message.
        message: String,
    },
    /// The answer was not what the route returns.
    #[error("rein-connect answered something unexpected: {0}")]
    Decode(String),
}

/// The typed vault client.
pub struct VaultClient<T> {
    transport: T,
}

impl<T: VaultTransport> VaultClient<T> {
    /// A client over `transport`.
    pub fn new(transport: T) -> Self {
        Self { transport }
    }

    /// The transport.
    pub fn transport(&self) -> &T {
        &self.transport
    }

    async fn call<R: DeserializeOwned>(
        &self,
        method: Method,
        path: &'static str,
        body: Option<&impl Serialize>,
        headers: Vec<(&'static str, String)>,
    ) -> Result<R, ClientError> {
        let body = body
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|error| ClientError::Decode(error.to_string()))?;
        let response = self
            .transport
            .send(VaultRequest {
                method,
                path,
                body,
                headers,
            })
            .await?;
        if response.status == 200 {
            return serde_json::from_slice(&response.body)
                .map_err(|error| ClientError::Decode(error.to_string()));
        }
        let error: rein_protocol::ConnectErrorBody = serde_json::from_slice(&response.body)
            .unwrap_or_else(|_| {
                rein_protocol::ConnectErrorBody::new("unknown", "no error body", None)
            });
        if error.code == VAULT_SYNC_OFF {
            return Err(ClientError::Off);
        }
        Err(ClientError::Refused {
            status: response.status,
            code: error.code,
            message: error.message,
        })
    }

    /// `GET /v1/vault/switch`.
    pub async fn switch(&self) -> Result<VaultSwitchResponse, ClientError> {
        self.call(Method::Get, "/v1/vault/switch", None::<&()>, Vec::new())
            .await
    }

    /// `POST /v1/vault/genesis`.
    pub async fn genesis(&self, key_id: String) -> Result<VaultKeyClaim, ClientError> {
        self.call(
            Method::Post,
            "/v1/vault/genesis",
            Some(&VaultGenesis { key_id }),
            Vec::new(),
        )
        .await
    }

    /// `POST /v1/vault/epoch`.
    pub async fn epoch(&self, change: &VaultEpochChange) -> Result<VaultKeyClaim, ClientError> {
        self.call(Method::Post, "/v1/vault/epoch", Some(change), Vec::new())
            .await
    }

    /// `GET /v1/vault/wraps`.
    pub async fn wraps(&self) -> Result<VaultWrapsResponse, ClientError> {
        self.call(Method::Get, "/v1/vault/wraps", None::<&()>, Vec::new())
            .await
    }

    /// `PUT /v1/vault/wraps`.
    pub async fn put_wraps(
        &self,
        wraps: Vec<VaultWrap>,
    ) -> Result<VaultWrapsPutResponse, ClientError> {
        self.call(
            Method::Put,
            "/v1/vault/wraps",
            Some(&VaultWrapsPut { wraps }),
            Vec::new(),
        )
        .await
    }

    /// `POST /v1/vault/push` at the switch revision the caller read as on.
    pub async fn push(
        &self,
        switch_revision: i64,
        records: Vec<VaultRecord>,
    ) -> Result<VaultPushResponse, ClientError> {
        self.call(
            Method::Post,
            "/v1/vault/push",
            Some(&VaultPush { records }),
            vec![(VAULT_SYNC_REVISION_HEADER, switch_revision.to_string())],
        )
        .await
    }

    /// `POST /v1/vault/pull`.
    pub async fn pull(
        &self,
        after_seq: u64,
        limit: Option<u32>,
    ) -> Result<VaultPullResponse, ClientError> {
        self.call(
            Method::Post,
            "/v1/vault/pull",
            Some(&VaultPull { after_seq, limit }),
            Vec::new(),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Canned {
        status: u16,
        body: Vec<u8>,
        seen: Mutex<Vec<VaultRequest>>,
    }

    #[async_trait]
    impl VaultTransport for Canned {
        async fn send(&self, request: VaultRequest) -> Result<VaultResponse, ClientError> {
            self.seen.lock().unwrap().push(request);
            Ok(VaultResponse {
                status: self.status,
                body: self.body.clone(),
            })
        }
    }

    fn canned(status: u16, body: serde_json::Value) -> VaultClient<Canned> {
        VaultClient::new(Canned {
            status,
            body: serde_json::to_vec(&body).unwrap(),
            seen: Mutex::new(Vec::new()),
        })
    }

    #[tokio::test]
    async fn a_push_carries_the_switch_revision() {
        let client = canned(200, serde_json::json!({ "acks": [], "last_seq": 0 }));
        client.push(7, Vec::new()).await.unwrap();
        let seen = client.transport().seen.lock().unwrap();
        assert_eq!(seen[0].path, "/v1/vault/push");
        assert_eq!(
            seen[0].headers,
            vec![(VAULT_SYNC_REVISION_HEADER, "7".to_string())]
        );
    }

    #[tokio::test]
    async fn a_refusal_as_off_reads_as_off() {
        let client = canned(
            403,
            serde_json::json!({ "code": VAULT_SYNC_OFF, "message": "off", "hint": null }),
        );
        assert_eq!(client.pull(0, None).await, Err(ClientError::Off));
        let client = canned(
            409,
            serde_json::json!({ "code": "vault_no_key", "message": "none", "hint": null }),
        );
        assert!(matches!(
            client.pull(0, None).await,
            Err(ClientError::Refused { status: 409, .. })
        ));
    }
}
