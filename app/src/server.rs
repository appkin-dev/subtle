//! The UI's local server: the page, an event stream, and a JSON API.
//!
//! Bound to 127.0.0.1 only. Every API call and the event stream need the per-launch
//! token, and the Host/Origin must be this server's own, so a web page open elsewhere
//! can neither read transcripts nor start a recording. The page itself is in this
//! program (web/), served from memory.

use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::serve::ListenerExt;
use axum::Router;
use serde_json::{json, Value};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

use crate::controller::{ApiError, Controller};

/// The page and what it loads.
const WEB: &[(&str, &str, &str)] = &[
    ("index.html", "text/html; charset=utf-8", include_str!("../web/index.html")),
    ("app.js", "text/javascript; charset=utf-8", include_str!("../web/app.js")),
    ("writing.js", "text/javascript; charset=utf-8", include_str!("../web/writing.js")),
    ("style.css", "text/css; charset=utf-8", include_str!("../web/style.css")),
];

pub struct Server {
    pub url: String,
    token: String,
    origins: Vec<String>,
    controller: Arc<Controller>,
    clients: Mutex<Vec<UnboundedSender<Value>>>,
}

impl Server {
    /// Serve on 127.0.0.1:`port` (0: any free port), on a runtime of its own.
    pub fn start(controller: Arc<Controller>, port: u16) -> Result<Arc<Server>, String> {
        let listener = std::net::TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("The window's server: {e}"))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let token: String = (0..32).map(|_| char::from(b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_"[rand::random::<u8>() as usize % 64])).collect();
        let server = Arc::new(Server {
            url: format!("http://127.0.0.1:{port}/?t={token}"),
            origins: vec![format!("127.0.0.1:{port}"), format!("localhost:{port}")],
            token,
            controller: controller.clone(),
            clients: Mutex::new(Vec::new()),
        });
        let weak = Arc::downgrade(&server);
        controller.listen(Box::new(move |event| {
            if let Some(server) = weak.upgrade() {
                server.broadcast(event);
            }
        }));
        let app = Router::new()
            .route("/events", get(events))
            .route("/api/{name}", post(api))
            .route("/", get(page))
            .route("/{file}", get(file))
            .with_state(server.clone());
        std::thread::Builder::new()
            .name("http".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("http").enable_all().build();
                let Ok(runtime) = runtime else { return };
                runtime.block_on(async move {
                    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
                    // Each event goes out at once: gathered into bigger packets, live text comes in jerks.
                    let listener = listener.tap_io(|tcp| {
                        let _ = tcp.set_nodelay(true);
                    });
                    let _ = axum::serve(listener, app).await;
                });
            })
            .map_err(|e| e.to_string())?;
        Ok(server)
    }

    pub fn broadcast(&self, event: &Value) {
        self.clients.lock().unwrap().retain(|client| client.send(event.clone()).is_ok());
    }

    fn host_ok(&self, headers: &HeaderMap) -> bool {
        headers.get(header::HOST).and_then(|h| h.to_str().ok()).is_some_and(|h| self.origins.iter().any(|o| o == h))
    }

    fn origin_ok(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::ORIGIN)
            .and_then(|h| h.to_str().ok())
            .and_then(|o| o.strip_prefix("http://"))
            .is_some_and(|o| self.origins.iter().any(|ours| ours == o))
    }
}

fn reply(status: StatusCode, kind: &'static str, body: impl Into<Body>) -> Response {
    let mut response = Response::new(body.into());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    response
}

fn error(status: StatusCode, message: &str) -> Response {
    reply(status, "application/json", json!({"error": message}).to_string())
}

async fn page(State(server): State<Arc<Server>>, headers: HeaderMap) -> Response {
    serve(&server, &headers, "index.html")
}

async fn file(State(server): State<Arc<Server>>, Path(name): Path<String>, headers: HeaderMap) -> Response {
    serve(&server, &headers, &name)
}

fn serve(server: &Server, headers: &HeaderMap, name: &str) -> Response {
    if !server.host_ok(headers) {
        return error(StatusCode::FORBIDDEN, "host");
    }
    match WEB.iter().find(|(n, _, _)| *n == name) {
        Some((_, kind, body)) => reply(StatusCode::OK, kind, *body),
        None => error(StatusCode::NOT_FOUND, "not found"),
    }
}

#[derive(serde::Deserialize)]
struct Token {
    t: Option<String>,
}

async fn events(State(server): State<Arc<Server>>, headers: HeaderMap, Query(token): Query<Token>) -> Response {
    if !server.host_ok(&headers) {
        return error(StatusCode::FORBIDDEN, "host");
    }
    if token.t.as_deref() != Some(server.token.as_str()) {
        return error(StatusCode::FORBIDDEN, "token");
    }
    let (tx, rx) = unbounded_channel::<Value>();
    server.clients.lock().unwrap().push(tx);
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|event| (Ok::<Event, Infallible>(Event::default().data(event.to_string())), rx))
    });
    let mut response = Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive")).into_response();
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn api(State(server): State<Arc<Server>>, Path(name): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    let token = headers.get("x-subtle-token").and_then(|t| t.to_str().ok());
    if !server.host_ok(&headers) || !server.origin_ok(&headers) || token != Some(server.token.as_str()) {
        return error(StatusCode::FORBIDDEN, "forbidden");
    }
    let args: Value = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&body) {
            Ok(args) => args,
            Err(e) => return reply(StatusCode::OK, "application/json", json!({"error": e.to_string()}).to_string()),
        }
    };
    let controller = server.controller.clone();
    let done = tokio::task::spawn_blocking(move || {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| controller.call(&name, &args)))
    })
    .await;
    let body = match done {
        Ok(Ok(Ok(result))) => json!({"ok": result}),
        Ok(Ok(Err(ApiError::Unknown(name)))) => return error(StatusCode::NOT_FOUND, &format!("no such action {name}")),
        Ok(Ok(Err(ApiError::Failed(message)))) => json!({"error": message}),
        _ => json!({"error": "Something went wrong inside Subtle (see subtle.log)"}),
    };
    reply(StatusCode::OK, "application/json", body.to_string())
}
