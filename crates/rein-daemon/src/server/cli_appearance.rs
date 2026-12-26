//! `POST /cli/appearance`: `reind theme` reading or changing how a connected
//! app looks.
//!
//! The look is kept by each app, so the daemon passes the call to one through
//! [`crate::app_appearance`], as it does for the agents' tools. This route is
//! the person's own: it takes the local access token, from this computer
//! only, and does not depend on what agents are allowed.

use std::net::SocketAddr;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rein_protocol::app_appearance::is_hex_color;
use rein_protocol::{
    AppAppearanceOp, AppCustomTheme, MAX_APP_THEME_NAME, ProtoError, ProtoErrorCode,
};
use serde::Deserialize;
use serde_json::json;

use super::{AppState, peer_is_loopback};
use crate::app_appearance::CallError;

/// One call.
#[derive(Deserialize)]
struct Call {
    /// The app, or `None` for the one used last.
    #[serde(default)]
    app: Option<String>,
    op: AppAppearanceOp,
}

fn refuse(status: StatusCode, code: ProtoErrorCode, message: &str, hint: &str) -> Response {
    (status, Json(ProtoError::new(code, message, hint))).into_response()
}

/// The bearer token of a request that no web page made: a browser names the
/// page in `Origin`, and none has a reason to call this.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    if headers.contains_key(header::ORIGIN) {
        return None;
    }
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// Whether a theme is only a short name and plain colours.
fn plain_theme(theme: &AppCustomTheme) -> bool {
    theme.name.chars().count() <= MAX_APP_THEME_NAME
        && !theme.name.chars().any(char::is_control)
        && [&theme.light, &theme.dark].into_iter().all(|mode| {
            [&mode.bg, &mode.side, &mode.fg, &mode.accent]
                .into_iter()
                .all(|color| is_hex_color(color))
        })
}

/// Answers one call.
pub(super) async fn handle(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !peer_is_loopback(peer) {
        return refuse(
            StatusCode::FORBIDDEN,
            ProtoErrorCode::Forbidden,
            "this is only for commands on the computer itself",
            "Run `reind theme` there",
        );
    }
    let allowed = bearer(&headers).is_some_and(|token| state.tokens.verify(token).unwrap_or(false));
    if !allowed {
        return refuse(
            StatusCode::UNAUTHORIZED,
            ProtoErrorCode::Unauthorized,
            "the local access token is missing or wrong",
            "Run the command as the user reind runs as, with the same --data-dir",
        );
    }
    let Ok(Call { app, op }) = serde_json::from_slice::<Call>(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            ProtoErrorCode::InvalidRequest,
            "this is not an appearance call this reind knows",
            "Update rein and try again",
        );
    };
    if let AppAppearanceOp::Update { change, .. } = &op
        && !change.custom_theme.as_ref().is_none_or(plain_theme)
    {
        return refuse(
            StatusCode::BAD_REQUEST,
            ProtoErrorCode::InvalidRequest,
            "a theme takes a short name and colours written as #rrggbb",
            "Correct the file and try again",
        );
    }
    let apps = &state.app_appearance;
    match apps.call(app.as_deref(), op).await {
        Ok((app, result)) => {
            Json(json!({"app": app, "apps": apps.apps(), "result": result})).into_response()
        }
        Err(CallError::NoApp) => refuse(
            StatusCode::CONFLICT,
            ProtoErrorCode::Conflict,
            "no rein app that can do this is connected to this computer",
            "Open rein, or update it, and try again",
        ),
        Err(CallError::UnknownApp) => refuse(
            StatusCode::CONFLICT,
            ProtoErrorCode::Conflict,
            "that app is not connected",
            "`reind theme show --json` lists the ones that are",
        ),
        Err(CallError::AppGone) => refuse(
            StatusCode::BAD_GATEWAY,
            ProtoErrorCode::Internal,
            "the app disconnected before it answered; a change may still have been saved",
            "`reind theme show` tells you",
        ),
        Err(CallError::TimedOut) => refuse(
            StatusCode::GATEWAY_TIMEOUT,
            ProtoErrorCode::Internal,
            "the app did not answer in time; a change may still have been saved",
            "Wake its device, then run `reind theme show`",
        ),
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;
    use rein_protocol::AppThemeColors;

    use super::*;

    #[test]
    fn a_web_page_is_refused_even_with_the_token() {
        let mut headers = HeaderMap::new();
        assert_eq!(bearer(&headers), None);
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer abc"),
        );
        assert_eq!(bearer(&headers), Some("abc"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:47800"),
        );
        assert_eq!(bearer(&headers), None);
    }

    #[test]
    fn a_theme_holds_colours_and_nothing_else() {
        let colors = |bg: &str| AppThemeColors {
            bg: bg.into(),
            side: "#eaf0f4".into(),
            fg: "#14222e".into(),
            accent: "#1f6fd1".into(),
        };
        let theme = |name: &str, bg: &str| AppCustomTheme {
            name: name.into(),
            light: colors(bg),
            dark: colors("#000000"),
        };
        assert!(plain_theme(&theme("Mine", "#ffffff")));
        assert!(!plain_theme(&theme("Mine", "url(x)")));
        assert!(!plain_theme(&theme("a\nb", "#ffffff")));
        assert!(!plain_theme(&theme(&"x".repeat(61), "#ffffff")));
    }
}
