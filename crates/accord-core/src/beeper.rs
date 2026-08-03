//! Beeper email-code login.
//!
//! Beeper's account API is not part of the Matrix spec and is not publicly documented. This
//! follows the flow used by Beeper's own web client (as documented by community reverse
//! engineering, e.g. github.com/0xdevalias/poc-beeper-password-reset):
//!
//! 1. `POST {api}/user/login`                         → `{ "request": "<id>" }`
//! 2. `POST {api}/user/login/email`    `{request, email}` (Beeper emails a 6-digit code)
//! 3. `POST {api}/user/login/response` `{request, response: "<code>"}` → `{ "token": "<jwt>" }`
//! 4. Matrix `POST /login` `{ "type": "org.matrix.login.jwt", "token": "<jwt>" }`
//!
//! The unauthenticated calls carry the static header Beeper's own clients send. The email and
//! code steps also carry an `appType` identifying the client: Beeper rejects requests without one
//! that it accepts (`old-client-login-disabled`). Beeper's open-source bridge manager (`bbctl`)
//! sends `"bbctl"`, which is the default here; it is configurable via
//! `BackendConfig::beeper_app_type`. Everything is isolated here so a change on Beeper's side
//! only touches this module.

use serde::Deserialize;
use serde_json::json;

use crate::{Error, Result};

pub const BEEPER_API: &str = "https://api.beeper.com";
pub const BEEPER_HOMESERVER: &str = "https://matrix.beeper.com";
pub const BEEPER_SERVER_NAME: &str = "beeper.com";
const PUBLIC_BEARER: &str = "Bearer BEEPER-PRIVATE-API-PLEASE-DONT-USE";
/// `appType` sent with the email and code steps (same value as Beeper's `bbctl`).
pub const DEFAULT_APP_TYPE: &str = "bbctl";

/// True for input the user would type to mean "my Beeper account".
pub fn is_beeper_server(input: &str) -> bool {
    let host = input
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split(['/', ':'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    host == "beeper.com" || host.ends_with(".beeper.com") || host == "beeper"
}

pub fn is_beeper_user(user_id: &str) -> bool {
    user_id.ends_with(":beeper.com")
}

#[derive(Clone)]
pub(crate) struct BeeperApi {
    base: String,
    app_type: String,
    http: reqwest::Client,
}

#[derive(Deserialize)]
struct StartResponse {
    request: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    token: String,
}

impl BeeperApi {
    pub(crate) fn new(base: impl Into<String>, app_type: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(concat!("Accord/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_default();
        Self { base: base.into().trim_end_matches('/').to_owned(), app_type: app_type.into(), http }
    }

    async fn post(&self, path: &str, body: serde_json::Value) -> Result<reqwest::Response> {
        let resp = self
            .http
            .post(format!("{}{path}", self.base))
            .header("Authorization", PUBLIC_BEARER)
            .json(&body)
            .send()
            .await
            .map_err(|e| Error::Beeper(e.to_string()))?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        let msg = v.get("error").and_then(|e| e.as_str()).unwrap_or(&text).to_owned();
        let code = v.get("errcode").and_then(|e| e.as_str()).unwrap_or_default();
        if status == reqwest::StatusCode::FORBIDDEN && path.ends_with("/response") {
            return Err(Error::Beeper("incorrect or expired code".into()));
        }
        Err(Error::Beeper(format!("{path}: HTTP {status} {code}: {msg}")))
    }

    /// Steps 1 + 2. Returns the request id to pass to [`Self::submit_code`].
    pub(crate) async fn request_code(&self, email: &str) -> Result<String> {
        let start: StartResponse =
            self.post("/user/login", json!({})).await?.json().await.map_err(|e| Error::Beeper(e.to_string()))?;
        self.post(
            "/user/login/email",
            json!({
                "request": start.request,
                "email": email.trim(),
                "appType": self.app_type,
                "onlyExistingAccounts": true,
            }),
        )
        .await?;
        Ok(start.request)
    }

    /// Step 3. Returns the JWT for `org.matrix.login.jwt`.
    pub(crate) async fn submit_code(&self, request: &str, code: &str) -> Result<String> {
        let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        let t: TokenResponse = self
            .post(
                "/user/login/response",
                json!({
                    "request": request,
                    "response": code,
                    "appType": self.app_type,
                    "onlyExistingAccounts": true,
                }),
            )
            .await?
            .json()
            .await
            .map_err(|e| Error::Beeper(e.to_string()))?;
        Ok(t.token)
    }
}

#[cfg(test)]
mod tests {
    use wiremock::{
        matchers::{body_json, header, method, path},
        Mock, MockServer, ResponseTemplate,
    };

    use super::*;

    #[test]
    fn detects_beeper_input() {
        assert!(is_beeper_server("beeper.com"));
        assert!(is_beeper_server("https://matrix.beeper.com/"));
        assert!(!is_beeper_server("matrix.org"));
        assert!(!is_beeper_server("notbeeper.com"));
    }

    #[tokio::test]
    async fn email_code_flow() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/user/login"))
            .and(header("Authorization", PUBLIC_BEARER))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"request": "req1", "type": ["email"]})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/user/login/email"))
            .and(body_json(
                json!({"request": "req1", "email": "me@example.com", "appType": "bbctl", "onlyExistingAccounts": true}),
            ))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/user/login/response"))
            .and(body_json(
                json!({"request": "req1", "response": "123456", "appType": "bbctl", "onlyExistingAccounts": true}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"token": "jwt!"})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/user/login/response"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;

        let api = BeeperApi::new(server.uri(), DEFAULT_APP_TYPE);
        let req = api.request_code("me@example.com").await.unwrap();
        assert_eq!(req, "req1");
        assert_eq!(api.submit_code(&req, "123 456").await.unwrap(), "jwt!");
        assert!(matches!(api.submit_code(&req, "000000").await, Err(Error::Beeper(m)) if m.contains("incorrect")));
    }
}
