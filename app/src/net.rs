//! HTTP clients. A server on this machine (the local language model, Ollama, LM
//! Studio) is never asked through a proxy: a corporate proxy would get 127.0.0.1. One
//! beyond it goes through the system's proxy, which an office network may require. An
//! API answers where it is asked: a redirect, which would carry the key's header
//! wherever it points, fails instead. Downloads follow redirects (Hugging Face's CDN).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::blocking::{Client, RequestBuilder, Response};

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

/// Kept between requests, so that one to an API need not open a connection and agree on
/// its encryption anew each time. In a Mutex, not made once for good: the system's proxy
/// is read when a client is made, and it changes with the network a laptop is in.
static LOCAL: Mutex<Option<Arc<Client>>> = Mutex::new(None);
static BEYOND: Mutex<Option<Arc<Client>>> = Mutex::new(None);

/// The client for this machine (`local`: no proxy) or beyond it (the system's), and
/// whether earlier requests went through it. Neither follows a redirect.
fn kept(local: bool) -> reqwest::Result<(Arc<Client>, bool)> {
    let mut slot = if local { &LOCAL } else { &BEYOND }.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(client) = &*slot {
        return Ok((client.clone(), true));
    }
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        // A connection the network has lost (another Wi-Fi, a night asleep) says nothing: the
        // request would wait out its time on it. Asked every few seconds while one is under
        // way, it is found dead in time to ask again on a new one; an unused one is not kept long.
        .http2_keep_alive_interval(Duration::from_secs(4))
        .http2_keep_alive_timeout(Duration::from_secs(4))
        .pool_idle_timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("Subtle/", env!("CARGO_PKG_VERSION")));
    if local {
        // A connection to this machine costs nothing, and llama-server closes one after 5 s
        // unused: a request sent just then would fail.
        builder = builder.no_proxy().pool_max_idle_per_host(0);
    }
    let client = Arc::new(builder.build()?);
    *slot = Some(client.clone());
    Ok((client, false))
}

/// Send `request`, giving up after `timeout`. Blocking: never on one of tokio's own
/// threads. Beyond this machine a failure drops the kept client with its connections, and
/// is tried once more on a new one if there is time left: the network, or its proxy, may
/// have changed since they were made.
pub fn send(local: bool, timeout: Duration, request: impl Fn(&Client) -> RequestBuilder) -> reqwest::Result<Response> {
    let deadline = Instant::now() + timeout;
    let (client, used) = kept(local)?;
    let failed = match request(&client).timeout(timeout).send() {
        Ok(response) => return Ok(response),
        Err(e) => e,
    };
    if local {
        return Err(failed);
    }
    {
        let mut slot = BEYOND.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|c| Arc::ptr_eq(c, &client)) {
            *slot = None; // not one another thread made since
        }
    }
    let left = deadline.saturating_duration_since(Instant::now());
    if !used || left < Duration::from_secs(1) {
        return Err(failed);
    }
    request(&kept(false)?.0).timeout(left).send()
}

pub const LOOPBACK: &[&str] = &["localhost", "127.0.0.1", "::1", "[::1]"];

/// Whether `address` is on this machine.
pub fn is_local(address: &str) -> bool {
    url::Url::parse(address)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .is_some_and(|host| LOOPBACK.contains(&host.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A server that answers `per_connection` requests, then cuts the connection at the
    /// next one without a word; it counts its connections.
    fn server(per_connection: usize) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let connections = Arc::new(AtomicUsize::new(0));
        let count = connections.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                count.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let mut buffer = [0u8; 4096];
                    for n in 0.. {
                        match stream.read(&mut buffer) {
                            Ok(0) | Err(_) => return,
                            Ok(_) if n == per_connection => return,
                            Ok(_) => stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap(),
                        }
                    }
                });
            }
        });
        (url, connections)
    }

    fn get(local: bool, url: &str) -> reqwest::Result<String> {
        send(local, Duration::from_secs(5), |c| c.get(url))?.text()
    }

    /// One test: they share the clients.
    #[test]
    fn connections_are_kept_and_replaced() {
        let (url, connections) = server(3);
        for _ in 0..3 {
            assert_eq!(get(false, &url).unwrap(), "ok");
        }
        assert_eq!(connections.load(Ordering::SeqCst), 1, "one connection for them all");
        assert_eq!(get(false, &url).unwrap(), "ok", "cut on the kept connection, asked again on a new one");
        assert_eq!(connections.load(Ordering::SeqCst), 2);

        let (url, connections) = server(3);
        for _ in 0..2 {
            assert_eq!(get(true, &url).unwrap(), "ok");
        }
        assert_eq!(connections.load(Ordering::SeqCst), 2, "none is kept on this machine");
        // one that takes the request and says nothing
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", silent.local_addr().unwrap());
        let start = Instant::now();
        assert!(send(false, Duration::from_millis(300), |c| c.get(&url)).unwrap_err().is_timeout());
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
