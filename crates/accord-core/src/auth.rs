//! Login flows. A [`PendingLogin`] owns a fresh client with its own store directory; completing
//! it hands the client to [`crate::AccountManager::finish_login`]. Dropping it unfinished
//! removes the directory again.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

use matrix_sdk::{
    authentication::oauth::registration::{ApplicationType, ClientMetadata, Localized, OAuthGrantType},
    ruma::{api::client::session::get_login_types::v3::LoginType, serde::Raw},
    utils::UrlOrQuery,
    Client,
};
use serde::{Deserialize, Serialize};
use url::Url;

use accord_store::{AccountId, AccountKind, Paths};

use crate::{
    beeper::{self, BeeperApi},
    client::{build_client, Server},
    config::OAuthClientConfig,
    session::AccountSecrets,
    Error, Result,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityProvider {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
}

/// What a homeserver lets us do, so the UI can show the right login screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginMethods {
    pub homeserver: String,
    pub kind: AccountKind,
    /// Next-gen auth (MSC3861 / MAS). Preferred whenever available (matrix.org).
    pub oauth: bool,
    pub password: bool,
    pub sso: bool,
    pub identity_providers: Vec<IdentityProvider>,
    pub jwt: bool,
    /// Beeper's email + code flow.
    pub beeper_email_code: bool,
}

/// Where a QR code sign-in is.
#[derive(Debug, Clone)]
pub enum QrLoginStep {
    /// Show this QR code (its raw bytes) for the other device to scan.
    ShowQr(Vec<u8>),
    /// The other device scanned it: type the two-digit code it shows.
    EnterCheckCode,
    /// Approve the sign-in on the other device (it may ask for this code).
    ConfirmOnOtherDevice(String),
    /// We scanned the other device's code: type this two-digit code on it.
    ShowCheckCode(u8),
    /// Bringing over encryption keys.
    Finishing,
}

pub struct PendingLogin {
    pub(crate) id: AccountId,
    pub(crate) client: Client,
    pub(crate) secrets: AccountSecrets,
    pub(crate) kind: AccountKind,
    pub methods: LoginMethods,
    paths: Paths,
    device_name: String,
    oauth_cfg: OAuthClientConfig,
    beeper_api: BeeperApi,
    beeper_request: Mutex<Option<String>>,
    /// Set when re-authenticating an existing account: reuse its device (and crypto store).
    pub(crate) reauth_device: Option<String>,
    pub(crate) done: AtomicBool,
}

impl Drop for PendingLogin {
    fn drop(&mut self) {
        if !self.done.load(Ordering::SeqCst) {
            let _ = self.paths.wipe_account(&self.id);
        }
    }
}

pub(crate) struct LoginContext<'a> {
    pub paths: &'a Paths,
    pub device_name: &'a str,
    pub oauth: &'a OAuthClientConfig,
    pub beeper_api: &'a str,
    pub beeper_app_type: &'a str,
    pub beeper_homeserver: &'a str,
}

impl PendingLogin {
    pub(crate) async fn start(ctx: LoginContext<'_>, server: &str) -> Result<Self> {
        let id = AccountId::new();
        let secrets = AccountSecrets::fresh();
        let is_beeper = beeper::is_beeper_server(server);
        let kind = if is_beeper { AccountKind::Beeper } else { AccountKind::Generic };
        let target = if is_beeper { Server::Homeserver(ctx.beeper_homeserver) } else { Server::Discover(server) };

        let client = match build_client(ctx.paths, &id, target, &secrets.store_key_bytes()).await {
            Ok(c) => c,
            Err(e) => {
                let _ = ctx.paths.wipe_account(&id);
                return Err(e);
            }
        };
        Self::with_client(ctx, id, client, secrets, kind, None).await
    }

    /// Sign an existing account in again (after its tokens were revoked), keeping its device id
    /// and therefore its encryption keys.
    pub(crate) async fn start_reauth(
        ctx: LoginContext<'_>,
        meta: &accord_store::AccountMeta,
        secrets: AccountSecrets,
        device_id: Option<String>,
    ) -> Result<Self> {
        let client =
            build_client(ctx.paths, &meta.id, Server::Homeserver(&meta.homeserver), &secrets.store_key_bytes()).await?;
        let this = Self::with_client(ctx, meta.id, client, secrets, meta.kind, device_id).await?;
        this.done.store(true, Ordering::SeqCst); // never wipe an existing account's data
        Ok(this)
    }

    async fn with_client(
        ctx: LoginContext<'_>,
        id: AccountId,
        client: Client,
        secrets: AccountSecrets,
        kind: AccountKind,
        reauth_device: Option<String>,
    ) -> Result<Self> {
        let is_beeper = kind == AccountKind::Beeper;

        let oauth = !is_beeper && client.oauth().server_metadata().await.is_ok();
        let mut methods = LoginMethods {
            homeserver: client.homeserver().to_string(),
            kind,
            oauth,
            password: false,
            sso: false,
            identity_providers: vec![],
            jwt: false,
            beeper_email_code: is_beeper,
        };
        if let Ok(types) = client.matrix_auth().get_login_types().await {
            for flow in types.flows {
                match flow {
                    LoginType::Password(_) => methods.password = true,
                    LoginType::Sso(sso) => {
                        methods.sso = true;
                        methods.identity_providers = sso
                            .identity_providers
                            .into_iter()
                            .map(|p| IdentityProvider { id: p.id, name: p.name, icon: p.icon.map(|i| i.to_string()) })
                            .collect();
                    }
                    other if other.login_type() == "org.matrix.login.jwt" => methods.jwt = true,
                    _ => {}
                }
            }
        }

        Ok(Self {
            id,
            client,
            secrets,
            kind,
            methods,
            paths: ctx.paths.clone(),
            device_name: ctx.device_name.to_owned(),
            oauth_cfg: ctx.oauth.clone(),
            beeper_api: BeeperApi::new(ctx.beeper_api, ctx.beeper_app_type),
            beeper_request: Mutex::new(None),
            reauth_device,
            done: AtomicBool::new(false),
        })
    }

    pub fn account_id(&self) -> AccountId {
        self.id
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    // ---- password ------------------------------------------------------------------------

    pub async fn login_password(&self, user: &str, password: &str) -> Result<()> {
        let b = self.client.matrix_auth().login_username(user, password);
        let b = match &self.reauth_device {
            Some(d) => b.device_id(d),
            None => b,
        };
        b.initial_device_display_name(&self.device_name).request_refresh_token().send().await?;
        Ok(())
    }

    // ---- JWT (Beeper step 4, or any `org.matrix.login.jwt` server) --------------------------

    pub async fn login_jwt(&self, token: &str) -> Result<()> {
        let mut data = serde_json::Map::new();
        data.insert("token".into(), token.into());
        let b = self.client.matrix_auth().login_custom("org.matrix.login.jwt", data).map_err(Error::other)?;
        let b = match &self.reauth_device {
            Some(d) => b.device_id(d),
            None => b,
        };
        b.initial_device_display_name(&self.device_name).request_refresh_token().send().await?;
        Ok(())
    }

    // ---- Beeper ---------------------------------------------------------------------------

    /// Sends the login code to `email`.
    pub async fn beeper_request_code(&self, email: &str) -> Result<()> {
        if self.kind != AccountKind::Beeper {
            return Err(Error::Unsupported("Beeper email login"));
        }
        let req = self.beeper_api.request_code(email).await?;
        *self.beeper_request.lock().unwrap() = Some(req);
        Ok(())
    }

    pub async fn beeper_submit_code(&self, code: &str) -> Result<()> {
        let req =
            self.beeper_request.lock().unwrap().clone().ok_or_else(|| Error::Invalid("request a code first".into()))?;
        let jwt = self.beeper_api.submit_code(&req, code).await?;
        self.login_jwt(&jwt).await
    }

    // ---- OAuth 2.0 / MAS --------------------------------------------------------------------

    fn client_metadata(&self, redirect_uri: &Url) -> Raw<ClientMetadata> {
        // RFC 8252: native apps use loopback (desktop) or a private-use scheme (Android).
        let mut m = ClientMetadata::new(
            ApplicationType::Native,
            // Authorization code for the browser; device code for signing in with a QR code.
            vec![
                OAuthGrantType::AuthorizationCode { redirect_uris: vec![redirect_uri.clone()] },
                OAuthGrantType::DeviceCode,
            ],
            Localized::new(self.oauth_cfg.client_uri.clone(), None),
        );
        m.client_name = Some(Localized::new(self.oauth_cfg.client_name.clone(), None));
        m.logo_uri = self.oauth_cfg.logo_uri.clone().map(|u| Localized::new(u, None));
        m.policy_uri = self.oauth_cfg.policy_uri.clone().map(|u| Localized::new(u, None));
        m.tos_uri = self.oauth_cfg.tos_uri.clone().map(|u| Localized::new(u, None));
        Raw::new(&m).expect("client metadata serialises")
    }

    /// Sign in by showing a QR code that an already signed-in device (Element X, another Accord)
    /// scans. Steps are reported on `steps`; the two-digit check code the other device shows is
    /// read from `check_code`. Ends signed in, then [`crate::AccountManager::finish_login`].
    pub async fn qr_login(
        &self,
        steps: tokio::sync::mpsc::UnboundedSender<QrLoginStep>,
        mut check_code: tokio::sync::mpsc::UnboundedReceiver<u8>,
    ) -> Result<()> {
        use futures_util::StreamExt;
        use matrix_sdk::authentication::oauth::qrcode::{GeneratedQrProgress, LoginProgress};
        if !self.methods.oauth {
            return Err(Error::Unsupported("QR code sign-in (needs a server with next-gen auth)"));
        }
        let redirect = Url::parse("http://127.0.0.1/").map_err(|e| Error::Other(e.to_string()))?;
        let registration = self.client_metadata(&redirect).into();
        let oauth = self.client.oauth();
        let login = oauth.login_with_qr_code(Some(&registration)).generate();
        let mut progress = login.subscribe_to_progress();
        let watcher = tokio::spawn(async move {
            while let Some(state) = progress.next().await {
                let step = match state {
                    LoginProgress::EstablishingSecureChannel(GeneratedQrProgress::QrReady(qr)) => {
                        QrLoginStep::ShowQr(qr.to_bytes())
                    }
                    LoginProgress::EstablishingSecureChannel(GeneratedQrProgress::QrScanned(sender)) => {
                        let _ = steps.send(QrLoginStep::EnterCheckCode);
                        if let Some(code) = check_code.recv().await {
                            let _ = sender.send(code).await;
                        }
                        continue;
                    }
                    LoginProgress::WaitingForToken { user_code } => QrLoginStep::ConfirmOnOtherDevice(user_code),
                    LoginProgress::SyncingSecrets => QrLoginStep::Finishing,
                    LoginProgress::Done => break,
                    LoginProgress::Starting => continue,
                };
                let _ = steps.send(step);
            }
        });
        let res = login.await;
        watcher.abort();
        res.map_err(|e| Error::Other(e.to_string()))
    }

    /// Sign in by scanning the QR code a signed-in device shows ("Link new device" in Element X
    /// or Accord). `qr` is the code's raw bytes. Steps are reported on `steps` (the check code
    /// to type on the other device, then approving there). Ends signed in, then
    /// [`crate::AccountManager::finish_login`].
    pub async fn qr_login_scanned(&self, qr: &[u8], steps: tokio::sync::mpsc::UnboundedSender<QrLoginStep>) -> Result<()> {
        use futures_util::StreamExt;
        use matrix_sdk::authentication::oauth::qrcode::{LoginProgress, QrCodeData};
        if !self.methods.oauth {
            return Err(Error::Unsupported("QR code sign-in (needs a server with next-gen auth)"));
        }
        let data = QrCodeData::from_bytes(qr).map_err(|e| Error::Invalid(e.to_string()))?;
        let redirect = Url::parse("http://127.0.0.1/").map_err(|e| Error::Other(e.to_string()))?;
        let registration = self.client_metadata(&redirect).into();
        let oauth = self.client.oauth();
        let login = oauth.login_with_qr_code(Some(&registration)).scan(&data);
        let mut progress = login.subscribe_to_progress();
        let watcher = tokio::spawn(async move {
            while let Some(state) = progress.next().await {
                let step = match state {
                    LoginProgress::EstablishingSecureChannel(p) => QrLoginStep::ShowCheckCode(p.check_code),
                    LoginProgress::WaitingForToken { user_code } => QrLoginStep::ConfirmOnOtherDevice(user_code),
                    LoginProgress::SyncingSecrets => QrLoginStep::Finishing,
                    LoginProgress::Done => break,
                    LoginProgress::Starting => continue,
                };
                let _ = steps.send(step);
            }
        });
        let res = login.await;
        watcher.abort();
        res.map_err(|e| Error::Other(e.to_string()))
    }

    /// Returns the URL to open in the browser. `redirect_uri` is either a loopback URL from
    /// [`loopback_redirect`] (Linux) or the app's private-use scheme, e.g.
    /// `dev.accord.app:/oauth/callback` (Android, delivered via an intent filter).
    pub async fn oauth_start(&self, redirect_uri: Url) -> Result<Url> {
        self.oauth_start_with(redirect_uri, false).await
    }

    /// Like [`Self::oauth_start`]; with `register`, the server's page opens on "create account".
    pub async fn oauth_start_with(&self, redirect_uri: Url, register: bool) -> Result<Url> {
        use matrix_sdk::ruma::api::client::discovery::get_authorization_server_metadata::v1::Prompt as OAuthPrompt;
        if !self.methods.oauth {
            return Err(Error::Unsupported("OAuth 2.0 login"));
        }
        let registration = self.client_metadata(&redirect_uri).into();
        let mut builder = self.client.oauth().login(
            redirect_uri,
            self.reauth_device.as_deref().map(Into::into),
            Some(registration),
            None,
        );
        if register {
            builder = builder.prompt(vec![OAuthPrompt::Create]);
        }
        Ok(builder.build().await?.url)
    }

    /// `callback` is the full redirect URL (or just its query string).
    pub async fn oauth_finish(&self, callback: &str) -> Result<()> {
        let arg = match Url::parse(callback) {
            Ok(u) => UrlOrQuery::Url(u),
            Err(_) => UrlOrQuery::Query(callback.trim_start_matches('?').to_owned()),
        };
        self.client.oauth().finish_login(arg).await?;
        Ok(())
    }

    // ---- Legacy SSO -------------------------------------------------------------------------

    pub async fn sso_start(&self, redirect_uri: &Url, idp: Option<&str>) -> Result<String> {
        Ok(self.client.matrix_auth().get_sso_login_url(redirect_uri.as_str(), idp).await?)
    }

    /// `callback` is the redirect URL containing `loginToken=…` (or just the query).
    pub async fn sso_finish(&self, callback: &str) -> Result<()> {
        let query = callback.split_once('?').map(|(_, q)| q).unwrap_or(callback);
        let token = url::form_urlencoded::parse(query.as_bytes())
            .find(|(k, _)| k == "loginToken")
            .map(|(_, v)| v.into_owned())
            .ok_or_else(|| Error::Invalid("no loginToken in SSO callback".into()))?;
        let b = self.client.matrix_auth().login_token(&token);
        let b = match &self.reauth_device {
            Some(d) => b.device_id(d),
            None => b,
        };
        b.initial_device_display_name(&self.device_name).request_refresh_token().send().await?;
        Ok(())
    }

    pub(crate) fn is_logged_in(&self) -> bool {
        self.client.session().is_some()
    }
}

/// Desktop helper: binds `http://localhost:<port>/` and resolves with the query string the
/// browser is redirected to. Works for both OAuth and SSO.
pub async fn loopback_redirect() -> Result<(Url, matrix_sdk::utils::local_server::LocalServerRedirectHandle)> {
    matrix_sdk::utils::local_server::LocalServerBuilder::new().spawn().await.map_err(Error::other)
}
