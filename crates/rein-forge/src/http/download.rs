//! Downloads of whole files, such as CI artifacts.
//!
//! The first request goes to the forge with the account's credential. Forges
//! answer it with the file, or with a signed link to their file storage on
//! another host. That link is followed without the credential, and so is
//! everything after it, back to the forge's own host included.

use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{ACCEPT, LOCATION};

use super::{ForgeHttp, HttpResponse};
use crate::error::{ForgeError, Result};

/// The time one download may take, redirects included.
#[cfg(not(test))]
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
#[cfg(test)]
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(5);

/// Links to another host one download follows.
const MAX_HOPS: usize = 4;

/// The most of an error answer that is read for its message.
const MAX_ERROR_BYTES: usize = 64 * 1024;

impl ForgeHttp {
    /// Downloads `url`, which is on the forge, up to `max_bytes`.
    ///
    /// A signed link never appears in an error: whoever has it can read the
    /// file.
    pub(crate) async fn download(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>> {
        if !self.may_send_credentials(url) {
            return Err(ForgeError::InvalidRequest(
                "rein refused a download that does not start at the forge".into(),
            ));
        }
        self.limiter.acquire(self.resource_for(url)).await?;
        tokio::time::timeout(DOWNLOAD_TIMEOUT, self.follow(url, max_bytes))
            .await
            .map_err(|_| ForgeError::Network("the download took too long".into()))?
    }

    async fn follow(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>> {
        let network = |error: reqwest::Error| {
            ForgeError::Network(self.sanitize(&error.without_url().to_string()))
        };
        let mut request = self.client.get(url).header(ACCEPT, "*/*");
        if let Some((name, value)) = &self.auth {
            request = request.header(name, value);
        }
        // The client itself follows a redirect that stays on this origin,
        // with the credential, and stops at any other one.
        let mut response = request
            .timeout(DOWNLOAD_TIMEOUT)
            .send()
            .await
            .map_err(network)?;
        let status = response.status();
        self.limiter.observe(
            self.resource_for(url),
            response.headers(),
            status != StatusCode::FORBIDDEN,
        );
        if !status.is_success() && !status.is_redirection() {
            return Err(self.refused(response).await);
        }

        let mut hops = 0;
        while response.status().is_redirection() {
            hops += 1;
            if hops > MAX_HOPS {
                return Err(ForgeError::Network(
                    "the forge's file storage redirected too often".into(),
                ));
            }
            let target = self.storage_address(&response)?;
            response = self
                .client
                .get(target)
                .header(ACCEPT, "*/*")
                .timeout(DOWNLOAD_TIMEOUT)
                .send()
                .await
                .map_err(network)?;
        }
        if !response.status().is_success() {
            return Err(ForgeError::Http {
                status: response.status().as_u16(),
                message: "the forge's file storage refused the download".into(),
            });
        }

        if response
            .content_length()
            .is_some_and(|length| length > max_bytes as u64)
        {
            return Err(self.too_large(max_bytes));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            if bytes.len() + chunk.len() > max_bytes {
                return Err(self.too_large(max_bytes));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    /// Where a redirect points, if it may be followed: an HTTPS address
    /// without credentials of its own. Plain HTTP is only for a forge that is
    /// itself configured with it.
    fn storage_address(&self, response: &reqwest::Response) -> Result<url::Url> {
        let target = response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|location| response.url().join(location).ok())
            .ok_or_else(|| {
                ForgeError::Parse("the forge named an invalid download address".into())
            })?;
        let secure = target.scheme() == "https"
            || (target.scheme() == "http" && self.base_url.starts_with("http://"));
        if !secure || !target.username().is_empty() || target.password().is_some() {
            return Err(ForgeError::InvalidRequest(
                "rein refused the forge's download address: it is not a plain HTTPS link".into(),
            ));
        }
        Ok(target)
    }

    /// The error for a download the forge itself refused.
    async fn refused(&self, response: reqwest::Response) -> ForgeError {
        let status = response.status();
        let headers = response.headers().clone();
        let body = self
            .read_body(response, MAX_ERROR_BYTES)
            .await
            .unwrap_or_default();
        if status == StatusCode::TOO_MANY_REQUESTS {
            return self.rate_limited(&headers, "the forge returned 429");
        }
        if status == StatusCode::FORBIDDEN
            && let Some(error) = self.forbidden_rate_limit_in(&headers, &body)
        {
            return error;
        }
        if status == StatusCode::GONE {
            return ForgeError::NotFound("the forge has deleted this file".into());
        }
        self.status_error(&HttpResponse {
            status,
            headers,
            body,
            content_type: None,
            from_cache: false,
            to_write: false,
        })
    }
}
