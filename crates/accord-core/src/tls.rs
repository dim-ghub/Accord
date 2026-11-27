//! HTTPS trust. Desktops verify certificates with the platform's verifier (reqwest's default).
//! On Android that verifier needs a Java support library and a JNI init the app doesn't ship,
//! and without them every request fails, so there Accord trusts Mozilla's root certificates
//! (`webpki-root-certs`) instead.

/// The root certificates to trust exclusively, or `None` for the platform's own.
pub(crate) fn roots() -> Option<Vec<reqwest::Certificate>> {
    #[cfg(target_os = "android")]
    {
        Some(
            webpki_root_certs::TLS_SERVER_ROOT_CERTS
                .iter()
                .filter_map(|der| reqwest::Certificate::from_der(der.as_ref()).ok())
                .collect(),
        )
    }
    #[cfg(not(target_os = "android"))]
    None
}

/// A reqwest client builder with the right trust for this platform.
pub(crate) fn http_builder() -> reqwest::ClientBuilder {
    let b = reqwest::Client::builder();
    match roots() {
        Some(certs) => b.tls_certs_only(certs),
        None => b,
    }
}

/// The Matrix client's HTTP client on Android: trusted roots from [`roots`], idle connections
/// closed after 30 s and TCP keep-alive, so the first request after the app wakes doesn't go out
/// on a socket the system already closed. `None` elsewhere (the SDK's own client).
pub(crate) fn mobile_http_client() -> Option<reqwest::Client> {
    if !cfg!(target_os = "android") {
        return None;
    }
    http_builder()
        .user_agent(concat!("Accord/", env!("CARGO_PKG_VERSION")))
        .pool_idle_timeout(std::time::Duration::from_secs(30))
        .tcp_keepalive(std::time::Duration::from_secs(15))
        .build()
        .inspect_err(|e| tracing::warn!("HTTP client: {e}"))
        .ok()
}
