use accord_store::AccountId;

/// Every fallible backend call returns this. Errors that concern one account carry its id so
/// the UI can show them on the right account instead of globally.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Sdk(#[from] matrix_sdk::Error),
    #[error(transparent)]
    Http(#[from] matrix_sdk::HttpError),
    #[error(transparent)]
    ClientBuild(#[from] matrix_sdk::ClientBuildError),
    #[error(transparent)]
    Store(#[from] accord_store::StoreError),
    #[error(transparent)]
    Timeline(#[from] matrix_sdk_ui::timeline::Error),
    #[error(transparent)]
    SyncService(#[from] matrix_sdk_ui::sync_service::Error),
    #[error(transparent)]
    OAuth(#[from] matrix_sdk::authentication::oauth::OAuthError),
    #[error(transparent)]
    Recovery(#[from] matrix_sdk::encryption::recovery::RecoveryError),
    #[error(transparent)]
    NotificationSettings(#[from] matrix_sdk::NotificationSettingsError),
    #[error("Beeper login failed: {0}")]
    Beeper(String),
    #[error("unknown account {0}")]
    UnknownAccount(AccountId),
    #[error("room {room} not found in account {account}")]
    UnknownRoom { account: AccountId, room: String },
    #[error("{user_id} is already signed in")]
    AlreadySignedIn { user_id: String, existing: AccountId },
    #[error("this homeserver does not support {0}")]
    Unsupported(&'static str),
    #[error("account {0} needs to sign in again")]
    NeedsReauth(AccountId),
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("{0}")]
    Other(String),
}

impl Error {
    pub(crate) fn other(e: impl std::fmt::Display) -> Self {
        Self::Other(e.to_string())
    }

    /// An error with its causes ("error sending request: …: connection reset"): transport
    /// errors say what actually went wrong only further down the chain.
    pub(crate) fn chained(e: &(dyn std::error::Error + 'static)) -> Self {
        let mut text = e.to_string();
        let mut cause = e.source();
        while let Some(c) = cause {
            let more = c.to_string();
            if !text.contains(&more) {
                text.push_str(": ");
                text.push_str(&more);
            }
            cause = c.source();
        }
        Self::Other(text)
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
