//! Building per-account `matrix_sdk::Client`s with isolated, encrypted stores.

use matrix_sdk::{
    encryption::{BackupDownloadStrategy, EncryptionSettings},
    Client,
};

use accord_store::{AccountId, Paths};

use crate::Result;

pub(crate) fn encryption_settings() -> EncryptionSettings {
    EncryptionSettings {
        auto_enable_cross_signing: true,
        backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
        auto_enable_backups: true,
    }
}

/// Where the client should point.
pub(crate) enum Server<'a> {
    /// User input: server name (`matrix.org`), or a URL. Runs `.well-known` discovery.
    Discover(&'a str),
    /// Already-resolved client-server API URL (restore path).
    Homeserver(&'a str),
}

pub(crate) async fn build_client(
    paths: &Paths,
    id: &AccountId,
    server: Server<'_>,
    store_key: &[u8],
) -> Result<Client> {
    let store_dir = paths.account_store_dir(id);
    let cache_dir = paths.account_cache_dir(id);
    std::fs::create_dir_all(&store_dir).map_err(crate::Error::other)?;
    std::fs::create_dir_all(&cache_dir).map_err(crate::Error::other)?;

    // Phones get the low-memory pool profile.
    let sqlite = if cfg!(target_os = "android") {
        matrix_sdk::SqliteStoreConfig::with_low_memory_config(&store_dir)
    } else {
        matrix_sdk::SqliteStoreConfig::new(&store_dir)
    }
    .key(Some(store_key));
    let builder = Client::builder()
        .sqlite_store_with_config_and_cache_path(sqlite, Some(&cache_dir))
        .handle_refresh_tokens()
        .with_encryption_settings(encryption_settings())
        .with_enable_share_history_on_invite(true);
    // Android: our own HTTP client, with Mozilla's roots (see `tls`) and connections that don't
    // outlive the phone dropping them while the app is in the background.
    let builder = match crate::tls::mobile_http_client() {
        Some(http) => builder.http_client(http),
        None => builder,
    };

    let builder = match server {
        Server::Discover(input) => builder.server_name_or_homeserver_url(input.trim()),
        Server::Homeserver(url) => builder.homeserver_url(url),
    };
    Ok(builder.build().await?)
}
