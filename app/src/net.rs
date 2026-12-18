//! HTTP clients. A server on this machine (the local language model, Ollama, LM
//! Studio) is never asked through a proxy: a corporate proxy would get 127.0.0.1. One
//! beyond it goes through the system's proxy, which an office network may require. An
//! API answers where it is asked: a redirect, which would carry the key's header
//! wherever it points, fails instead. Downloads follow redirects (Hugging Face's CDN).

use std::time::Duration;

/// The async client downloads use: the system's proxy, redirects followed.
pub fn client(follow: bool, timeout: Option<Duration>) -> reqwest::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .user_agent(concat!("Subtle/", env!("CARGO_PKG_VERSION")));
    if !follow {
        builder = builder.redirect(reqwest::redirect::Policy::none());
    }
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    builder.build()
}

/// A blocking client for one request: `local` (no proxy) or through the system's proxy,
/// never following a redirect, giving up after `timeout`.
pub fn blocking(local: bool, timeout: Duration) -> reqwest::Result<reqwest::blocking::Client> {
    let mut builder = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(15).min(timeout))
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("Subtle/", env!("CARGO_PKG_VERSION")));
    if local {
        builder = builder.no_proxy();
    }
    builder.build()
}

pub const LOOPBACK: &[&str] = &["localhost", "127.0.0.1", "::1", "[::1]"];

/// Whether `address` is on this machine.
pub fn is_local(address: &str) -> bool {
    url::Url::parse(address)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .is_some_and(|host| LOOPBACK.contains(&host.as_str()))
}
