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
use matrix_sdk::ruma::RoomId;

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
        let http = crate::tls::http_builder()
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

/// How one Beeper network bridge is doing, from Beeper's account API.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BridgeStatus {
    /// Accord's protocol id (`whatsapp`, `telegram`, …).
    pub protocol: String,
    /// Beeper's state name: CONNECTED, CONNECTING, BACKFILLING, TRANSIENT_DISCONNECT,
    /// BAD_CREDENTIALS, LOGGED_OUT, UNKNOWN_ERROR, …
    pub state: String,
    /// What Beeper says about it, when something is wrong.
    pub message: Option<String>,
    /// Each signed-in login on the network (a network can have several).
    pub logins: Vec<RemoteLogin>,
}

/// One login on a network (e.g. one WhatsApp number).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RemoteLogin {
    /// The bridge's login id (what `logout <id>` takes).
    pub id: String,
    /// The name the network gives it (phone number, username), if known.
    pub name: Option<String>,
    pub state: String,
    pub message: Option<String>,
}

impl BridgeStatus {
    pub fn ok(&self) -> bool {
        matches!(self.state.as_str(), "CONNECTED" | "BACKFILLING" | "RUNNING" | "CONNECTING")
    }

    /// Needs the person to sign in to the network again.
    pub fn needs_login(&self) -> bool {
        matches!(self.state.as_str(), "BAD_CREDENTIALS" | "LOGGED_OUT")
    }
}

impl crate::account::Account {
    /// Archive or unarchive a chat, the way Beeper's own apps do (`com.beeper.inbox.done`).
    pub async fn set_archived(&self, room: &RoomId, archived: bool) -> Result<()> {
        use matrix_sdk::ruma::{events::RoomAccountDataEventType, serde::Raw};
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let content = serde_json::json!({ "updated_ts": now, "at_ts": if archived { now } else { 0 } });
        let raw = Raw::new(&content).map_err(|e| Error::Other(e.to_string()))?.cast_unchecked();
        self.room(room)?.set_account_data_raw(RoomAccountDataEventType::from("com.beeper.inbox.done"), raw).await?;
        self.refresh_room(&self.room(room)?).await;
        Ok(())
    }

    /// Turn disappearing messages on (`Some(ms)`, after the message is read) or off.
    pub async fn set_disappearing(&self, room: &RoomId, ms: Option<u64>) -> Result<()> {
        let content = serde_json::json!({ "type": "after_read", "timer": ms.unwrap_or(0) });
        self.room(room)?.send_state_event_raw("com.beeper.disappearing_timer", "", content).await?;
        Ok(())
    }

    /// Connection state of each network bridge on this Beeper account.
    pub async fn bridge_states(&self) -> Result<Vec<BridgeStatus>> {
        let token = self.client.access_token().ok_or_else(|| Error::Other("not signed in".into()))?;
        let res = crate::tls::http_builder()
            .build()
            .map_err(|e| Error::Other(e.to_string()))?
            .get(format!("{BEEPER_API}/whoami"))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| Error::Other(e.to_string()))?;
        let v: serde_json::Value = res.json().await.map_err(|e| Error::Other(e.to_string()))?;
        Ok(parse_bridge_states(&v))
    }
}

/// Each bridge and its logins, from Beeper's `/whoami`.
pub fn parse_bridge_states(v: &serde_json::Value) -> Vec<BridgeStatus> {
    {
        let mut out = Vec::new();
        let Some(bridges) = v.pointer("/user/bridges").and_then(|b| b.as_object()) else { return out };
        for (name, b) in bridges {
            let protocol = crate::bridge::normalise_protocol(name).to_owned();
            let logins: Vec<RemoteLogin> = b
                .get("remoteState")
                .and_then(|r| r.as_object())
                .map(|m| {
                    m.iter()
                        .map(|(id, r)| {
                            let s = |k: &str| r.get(k).and_then(|v| v.as_str()).map(ToOwned::to_owned);
                            RemoteLogin {
                                id: s("remote_id").unwrap_or_else(|| id.clone()),
                                name: s("remote_name").filter(|n| !n.is_empty()),
                                state: s("state_event").unwrap_or_else(|| "UNKNOWN".into()),
                                message: s("message").or_else(|| s("error")),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            // The remote (network login) state is what matters; fall back to the bridge's own.
            let remote = b.get("remoteState").and_then(|r| r.as_object()).and_then(|r| r.values().next());
            let (state, message) = match remote {
                Some(r) => (
                    r.get("state_event").and_then(|s| s.as_str()).unwrap_or("UNKNOWN").to_owned(),
                    r.get("message").or(r.get("error")).and_then(|m| m.as_str()).map(ToOwned::to_owned),
                ),
                None => (
                    b.pointer("/bridgeState/stateEvent").and_then(|s| s.as_str()).unwrap_or("UNKNOWN").to_owned(),
                    None,
                ),
            };
            out.push(BridgeStatus { protocol, state, message, logins });
        }
        out
    }
}

impl crate::account::Account {
    /// Start signing in to a network: open the chat with its bridge bot and send `login`.
    /// The bot answers in that chat (a QR code, a code to enter, or questions).
    pub async fn connect_network(&self, protocol: &str) -> Result<matrix_sdk::ruma::OwnedRoomId> {
        self.bridge_command(protocol, "login").await
    }

    /// Send a command to a network's bridge bot (in your chat with it) and return that chat,
    /// where the bot answers: `start-chat <identifier>` opens a chat with someone on the network,
    /// `search <query>` lists people there.
    pub async fn bridge_command(&self, protocol: &str, command: &str) -> Result<matrix_sdk::ruma::OwnedRoomId> {
        let bot_local = match protocol {
            "gmessages" => "gmessagesbot".to_owned(),
            "discord" => "discordbot".to_owned(),
            p => format!("{p}bot"),
        };
        let bot = format!("@{bot_local}:beeper.local");
        let room = self.open_dm(&bot).await?;
        if let Ok(r) = self.room(&room) {
            use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
            r.send(RoomMessageEventContent::text_plain(command)).await?;
        }
        Ok(room)
    }

    /// Accept a message request (the bridge tells the network, and the chat joins the inbox).
    pub async fn accept_message_request(&self, room: &matrix_sdk::ruma::RoomId) -> Result<()> {
        self.room(room)?.send_raw("com.beeper.accept_message_request", serde_json::json!({})).await?;
        Ok(())
    }

    /// Delete a message request: the bridge deletes the chat on the network, then we leave it.
    pub async fn delete_message_request(&self, room: &matrix_sdk::ruma::RoomId) -> Result<()> {
        let r = self.room(room)?;
        let _ = r.send_raw("com.beeper.delete_chat", serde_json::json!({ "from_message_request": true })).await;
        r.leave().await?;
        Ok(())
    }
}

#[cfg(test)]
mod bridge_state_tests {
    use super::*;

    #[test]
    fn logins_from_whoami() {
        let v = serde_json::json!({"user": {"bridges": {
            "whatsapp": {"bridgeState": {"stateEvent": "RUNNING"}, "remoteState": {
                "123": {"state_event": "CONNECTED", "remote_id": "123", "remote_name": "+44 7700 900000"},
                "456": {"state_event": "BAD_CREDENTIALS", "remote_id": "456", "message": "Logged out from phone"}
            }},
            "signal": {"bridgeState": {"stateEvent": "RUNNING"}}
        }}});
        let mut b = parse_bridge_states(&v);
        b.sort_by(|a, b| a.protocol.cmp(&b.protocol));
        assert_eq!(b[0].protocol, "signal");
        assert!(b[0].logins.is_empty());
        assert_eq!(b[1].logins.len(), 2);
        let bad = b[1].logins.iter().find(|l| l.id == "456").unwrap();
        assert_eq!(bad.state, "BAD_CREDENTIALS");
        assert_eq!(bad.message.as_deref(), Some("Logged out from phone"));
        assert!(b[1].logins.iter().any(|l| l.name.as_deref() == Some("+44 7700 900000")));
    }
}
