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
