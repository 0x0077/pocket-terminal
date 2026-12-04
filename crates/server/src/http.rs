use crate::{
    auth,
    hosted::{self, Host},
    native::Desktop,
};
use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, Path, Request, State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use include_dir::{Dir, include_dir};
use pocket_protocol::{
    Ack, Action, ActionRequest, ActionResult, ApiError, HEARTBEAT, ResizeRequest, Sessions,
    Snapshot, SocketAction, validate_text,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, OnceLock},
    time::Duration,
};
use tower_http::compression::CompressionLayer;

static WEB: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/../../web");

pub type HostSlot = Arc<OnceLock<Arc<Host>>>;

#[derive(Clone)]
pub enum Backend {
    Native(Desktop),
    Hosted(HostSlot),
}

impl Backend {
    async fn sessions(&self) -> Result<Sessions, String> {
        match self {
            Backend::Native(desktop) => desktop.sessions().await,
            Backend::Hosted(_) => Ok(Sessions {
                sessions: vec![self.host()?.session()],
                notice: Some(
                    "托管模式：直接连接该进程的终端，不切换焦点、不占用剪贴板，电脑锁屏也能用。"
                        .into(),
                ),
            }),
        }
    }

    async fn snapshot(&self, id: String) -> Result<Snapshot, String> {
        match self {
            Backend::Native(desktop) => desktop.snapshot(id).await,
            Backend::Hosted(_) => Ok(self.hosted(&id)?.snapshot()),
        }
    }

    async fn action(&self, id: String, request: ActionRequest) -> Result<ActionResult, String> {
        match self {
            Backend::Native(desktop) => desktop.action(id, request).await,
            Backend::Hosted(_) => {
                let host = self.hosted(&id)?;
                if request.id.is_some_and(|id| !host.first_time(id)) {
                    return Ok(ActionResult {
                        message: "已发送。".into(),
                    });
                }
                host.act(request.action).await
            }
        }
    }

    fn host(&self) -> Result<Arc<Host>, String> {
        match self {
            Backend::Hosted(slot) => slot
                .get()
                .cloned()
                .ok_or_else(|| "托管程序正在启动，请稍后重试。".into()),
            Backend::Native(_) => Err("当前不是托管模式。".into()),
        }
    }

    fn hosted(&self, id: &str) -> Result<Arc<Host>, String> {
        if id != hosted::HOSTED_ID {
            return Err("窗口不存在，请刷新列表。".into());
        }
        self.host()
    }
}

#[derive(Clone)]
struct AppState {
    backend: Backend,
    token: Arc<str>,
    scheme: &'static str,
}

pub fn router(backend: Backend, token: String, scheme: &'static str) -> Router {
    let state = AppState {
        backend,
        token: token.into(),
        scheme,
    };
    let api = Router::new()
        .route("/sessions", get(sessions))
        .route("/sessions/{id}/snapshot", get(snapshot))
        .route("/sessions/{id}/actions", post(action))
        .route("/poll", get(poll))
        .route("/resize", post(resize))
        .route_layer(middleware::from_fn_with_state(state.clone(), authenticate));
    Router::new()
        .nest("/api", api)
        .route("/live", get(live))
        .fallback(static_file)
        .layer(DefaultBodyLimit::max(32 * 1024))
        .layer(middleware::from_fn(security_headers))
        .layer(CompressionLayer::new())
        .with_state(state)
}

async fn authenticate(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let token = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if !token.is_some_and(|value| auth::matches(&state.token, value)) {
        return failure(StatusCode::UNAUTHORIZED, "配对码无效，请重新连接");
    }
    if request.headers().contains_key(header::ORIGIN) && !same_origin(&state, request.headers()) {
        return failure(StatusCode::FORBIDDEN, "拒绝跨站请求");
    }
    if request
        .headers()
        .get("sec-fetch-site")
        .is_some_and(|value| value == "cross-site")
    {
        return failure(StatusCode::FORBIDDEN, "拒绝跨站请求");
    }
    next.run(request).await
}

fn same_origin(state: &AppState, headers: &axum::http::HeaderMap) -> bool {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let expected = host.map(|host| format!("{}://{host}", state.scheme));
    headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        == expected.as_deref()
}

// Browsers cannot set headers on a WebSocket: token comes first, and same-origin is mandatory.
async fn live(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(resume): axum::extract::Query<PollQuery>,
    upgrade: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    if !same_origin(&state, &headers) {
        return failure(StatusCode::FORBIDDEN, "拒绝跨站请求");
    }
    let Ok(upgrade) = upgrade else {
        return failure(StatusCode::UPGRADE_REQUIRED, "需要 WebSocket 连接");
    };
    let host = match state.backend.host() {
        Ok(host) => host,
        Err(error) => return failure(StatusCode::CONFLICT, &error),
    };
    upgrade
        .max_message_size(64 * 1024)
        .on_upgrade(move |socket| push(socket, host, state.token, resume))
}

async fn push(mut socket: WebSocket, host: Arc<Host>, token: Arc<str>, resume: PollQuery) {
    let presented = tokio::time::timeout(Duration::from_secs(10), socket.recv()).await;
    let Ok(Some(Ok(Message::Text(presented)))) = presented else {
        return;
    };
    if !auth::matches(&token, presented.as_str()) {
        let _ = socket
            .send(Message::Close(Some(CloseFrame {
                code: 4401,
                reason: "unauthorized".into(),
            })))
            .await;
        return;
    }
    let _watcher = host.watch();
    let (mut next, mut epoch, mut chat) = (
        resume.from,
        resume.epoch,
        resume.chat_generation.zip(resume.chat),
    );
    loop {
        let notified = host.changed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let (frame, fresh) = host.frame(next, epoch, chat);
        if fresh {
            let exited = frame.exited;
            (next, epoch) = (Some(frame.next), frame.epoch);
            let more_chat = frame
                .chat
                .as_ref()
                .is_some_and(|delta| !delta.items.is_empty());
            if let Some(delta) = &frame.chat {
                chat = Some((delta.generation, delta.start + delta.items.len() as u64));
            }
            let body = serde_json::to_string(&frame).unwrap_or_default();
            if socket.send(Message::Text(body.into())).await.is_err() {
                return;
            }
            if exited {
                let _ = socket
                    .send(Message::Close(Some(CloseFrame {
                        code: 1000,
                        reason: "exited".into(),
                    })))
                    .await;
                return;
            }
            if frame.data.is_some() || frame.reset.is_some() || more_chat {
                continue;
            }
        }
        tokio::select! {
            _ = notified => {
                // A short pause lets one TUI redraw land in a single message instead of many.
                tokio::time::sleep(Duration::from_millis(8)).await;
            }
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                Some(Ok(Message::Text(text))) => {
                    if let Ok(size) = serde_json::from_str::<ResizeRequest>(text.as_str()) {
                        if let Err(error) = host.resize_remote(size.rows, size.cols) {
                            let reply = serde_json::to_string(&ApiError { error }).unwrap_or_default();
                            if socket.send(Message::Text(reply.into())).await.is_err() {
                                return;
                            }
                        }
                    } else if let Ok(SocketAction { id, action }) = serde_json::from_str(text.as_str()) {
                        let outcome = match &action {
                            Action::Text { text, .. } => validate_text(text).map_err(str::to_owned),
                            Action::Key { .. } => Ok(()),
                        };
                        let outcome = match outcome {
                            Ok(()) if host.first_time(id) => {
                                audit(hosted::HOSTED_ID, &action);
                                host.act(action).await.map(|_| ())
                            }
                            Ok(()) => Ok(()),
                            Err(error) => Err(error),
                        };
                        let reply = serde_json::to_string(&Ack { ack: id, error: outcome.err() })
                            .unwrap_or_default();
                        if socket.send(Message::Text(reply.into())).await.is_err() {
                            return;
                        }
                    }
                }
                Some(Ok(_)) => {}
            },
            // Phones switching networks leave sockets that look open; a steady beat lets them notice fast.
            _ = tokio::time::sleep(Duration::from_secs(5)) => {
                if socket.send(Message::Text(HEARTBEAT.into())).await.is_err() {
                    return;
                }
            }
        }
    }
}

async fn sessions(State(state): State<AppState>) -> Response {
    match state.backend.sessions().await {
        Ok(sessions) => Json(sessions).into_response(),
        Err(error) => failure(StatusCode::SERVICE_UNAVAILABLE, &error),
    }
}

async fn snapshot(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    if !valid_id(&id) {
        return failure(StatusCode::BAD_REQUEST, "终端窗口标识无效");
    }
    match state.backend.snapshot(id).await {
        Ok(snapshot) => {
            let tag = snapshot_tag(&snapshot);
            let unchanged = headers
                .get(header::IF_NONE_MATCH)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.trim_start_matches("W/") == tag);
            let etag = [(header::ETAG, tag)];
            if unchanged {
                (StatusCode::NOT_MODIFIED, etag).into_response()
            } else {
                (etag, Json(snapshot)).into_response()
            }
        }
        Err(error) => failure(StatusCode::CONFLICT, &error),
    }
}

fn snapshot_tag(snapshot: &Snapshot) -> String {
    let mut hash = Sha256::new();
    for part in [
        snapshot.session.id.as_bytes(),
        snapshot.session.title.as_bytes(),
        snapshot.text.as_bytes(),
        &[u8::from(snapshot.truncated)],
    ] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    let digest = hash.finalize();
    format!(
        "\"{}\"",
        digest[..12]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}

async fn action(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<ActionRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let request = match payload {
        Ok(Json(request)) => request,
        Err(_) => return failure(StatusCode::BAD_REQUEST, "输入请求格式无效或超过大小限制"),
    };
    if !valid_id(&id) {
        return failure(StatusCode::BAD_REQUEST, "终端窗口标识无效");
    }
    if let Err(error) = validate_action(&request) {
        return failure(StatusCode::BAD_REQUEST, error);
    }
    audit(&id, &request.action);
    match state.backend.action(id, request).await {
        Ok(result) => Json(result).into_response(),
        Err(error) => failure(StatusCode::CONFLICT, &error),
    }
}

async fn resize(
    State(state): State<AppState>,
    payload: Result<Json<ResizeRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(Json(request)) = payload else {
        return failure(StatusCode::BAD_REQUEST, "尺寸请求格式无效");
    };
    match state
        .backend
        .host()
        .and_then(|host| host.resize_remote(request.rows, request.cols))
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => failure(StatusCode::CONFLICT, &error),
    }
}

#[derive(serde::Deserialize)]
struct PollQuery {
    from: Option<u64>,
    #[serde(default)]
    epoch: u64,
    chat: Option<u64>,
    chat_generation: Option<u64>,
}

const POLL_WAIT: Duration = Duration::from_secs(15);

async fn poll(
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<PollQuery>,
) -> Response {
    let host = match state.backend.host() {
        Ok(host) => host,
        Err(error) => return failure(StatusCode::CONFLICT, &error),
    };
    let _watcher = host.watch();
    let deadline = tokio::time::Instant::now() + POLL_WAIT;
    let mut waited = false;
    loop {
        let notified = host.changed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if waited {
            // A short pause lets one TUI redraw land in a single response instead of many.
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let chat = query.chat_generation.zip(query.chat);
        let (frame, fresh) = host.frame(query.from, query.epoch, chat);
        if fresh || tokio::time::timeout_at(deadline, notified).await.is_err() {
            return Json(frame).into_response();
        }
        waited = true;
    }
}

fn audit(id: &str, action: &Action) {
    match action {
        Action::Text { text, enter } => crate::say!(
            "[远程输入] 窗口 {id}：文本 {} 字节{}",
            text.len(),
            if *enter { " + Enter" } else { "" }
        ),
        Action::Key { key } => crate::say!("[远程输入] 窗口 {id}：按键 {key:?}"),
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
}

fn validate_action(request: &ActionRequest) -> Result<(), &'static str> {
    if request.expected_title.len() > 4096 {
        return Err("窗口标题过长，请重新读取终端");
    }
    match &request.action {
        Action::Text { text, .. } => validate_text(text),
        Action::Key { .. } => Ok(()),
    }
}

static ASSET_TAGS: LazyLock<HashMap<&'static str, String>> = LazyLock::new(|| {
    ASSETS
        .iter()
        .filter_map(|(_, path, _)| {
            let file = WEB.get_file(path)?;
            let digest = Sha256::digest(file.contents());
            let hex: String = digest[..12].iter().map(|b| format!("{b:02x}")).collect();
            Some((*path, format!("\"{hex}\"")))
        })
        .collect()
});

const ASSETS: [(&str, &str, &str); 5] = [
    ("/", "index.html", "text/html; charset=utf-8"),
    ("/style.css", "style.css", "text/css; charset=utf-8"),
    ("/boot.js", "boot.js", "text/javascript; charset=utf-8"),
    (
        "/pkg/pocket_web.js",
        "pkg/pocket_web.js",
        "text/javascript; charset=utf-8",
    ),
    (
        "/pkg/pocket_web_bg.wasm",
        "pkg/pocket_web_bg.wasm",
        "application/wasm",
    ),
];

async fn static_file(request: Request) -> Response {
    if request.method() != axum::http::Method::GET && request.method() != axum::http::Method::HEAD {
        return failure(StatusCode::METHOD_NOT_ALLOWED, "不支持该请求方式");
    }
    let route = match request.uri().path() {
        "/index.html" => "/",
        other => other,
    };
    let Some(&(_, path, content_type)) = ASSETS.iter().find(|(r, _, _)| *r == route) else {
        return failure(StatusCode::NOT_FOUND, "页面不存在");
    };
    match (WEB.get_file(path), ASSET_TAGS.get(path)) {
        (Some(file), Some(tag)) => {
            let headers = [
                (header::CONTENT_TYPE, content_type),
                (header::ETAG, tag.as_str()),
                (header::CACHE_CONTROL, "no-cache"),
            ];
            let fresh = request
                .headers()
                .get(header::IF_NONE_MATCH)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.trim_start_matches("W/") == tag);
            if fresh {
                (StatusCode::NOT_MODIFIED, headers).into_response()
            } else {
                (headers, file.contents()).into_response()
            }
        }
        _ => failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "网页资源尚未构建，请先运行构建脚本",
        ),
    }
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    if !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert("content-security-policy", HeaderValue::from_static("default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"));
    response
}

fn failure(status: StatusCode, error: &str) -> Response {
    (
        status,
        Json(ApiError {
            error: error.to_owned(),
        }),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    fn app() -> Router {
        router(
            Backend::Native(Desktop::new()),
            "unit-test-credential".to_owned(),
            "http",
        )
    }

    #[tokio::test]
    async fn terminal_reads_and_writes_require_authentication() {
        for (method, uri) in [
            ("GET", "/api/sessions"),
            ("GET", "/api/sessions/window-1/snapshot"),
            ("POST", "/api/sessions/window-1/actions"),
        ] {
            let response = app()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }
    }

    #[tokio::test]
    async fn authorized_but_cross_origin_request_is_rejected_before_desktop_access() {
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/api/sessions")
                    .header(header::AUTHORIZATION, "Bearer unit-test-credential")
                    .header(header::HOST, "127.0.0.1:7443")
                    .header(header::ORIGIN, "http://other.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn invalid_input_is_rejected_before_desktop_access() {
        let response = app().oneshot(Request::builder().method("POST").uri("/api/sessions/window-1/actions")
            .header(header::AUTHORIZATION, "Bearer unit-test-credential")
            .header(header::HOST, "127.0.0.1:7443")
            .header(header::ORIGIN, "http://127.0.0.1:7443")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"expected_title":"test","action":{"kind":"text","text":"\u0003","enter":true}}"#)).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn secrets_are_not_static_assets() {
        for uri in [
            "/.pocket-terminal/token",
            "/pkg/../../Cargo.toml",
            "/not-present",
        ] {
            let response = app()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
    }

    #[tokio::test]
    async fn cloudflare_uses_public_https_origin_without_trusting_proxy_headers() {
        for (origin, expected) in [
            ("https://test.trycloudflare.com", StatusCode::BAD_REQUEST),
            ("http://test.trycloudflare.com", StatusCode::FORBIDDEN),
            ("https://other.example", StatusCode::FORBIDDEN),
        ] {
            let response = router(
                Backend::Native(Desktop::new()),
                "test-credential".to_owned(),
                "https",
            )
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/sessions/test/actions")
                    .header(header::AUTHORIZATION, "Bearer test-credential")
                    .header(header::HOST, "test.trycloudflare.com")
                    .header(header::ORIGIN, origin)
                    .header("x-forwarded-proto", "http")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
            assert_eq!(response.status(), expected);
        }
    }

    #[tokio::test]
    async fn live_socket_requires_same_origin() {
        for origin in [None, Some("http://other.example")] {
            let mut request = Request::builder()
                .uri("/live")
                .header(header::HOST, "127.0.0.1:7443")
                .header(header::CONNECTION, "upgrade")
                .header(header::UPGRADE, "websocket")
                .header(header::SEC_WEBSOCKET_VERSION, "13")
                .header(header::SEC_WEBSOCKET_KEY, "dGhlIHNhbXBsZSBub25jZQ==");
            if let Some(origin) = origin {
                request = request.header(header::ORIGIN, origin);
            }
            let response = app()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
    }

    #[tokio::test]
    async fn static_assets_revalidate_with_etag_and_compress() {
        let first = app()
            .oneshot(
                Request::builder()
                    .uri("/style.css")
                    .header(header::ACCEPT_ENCODING, "gzip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        assert_eq!(first.headers()[header::CACHE_CONTROL], "no-cache");
        assert_eq!(first.headers()[header::CONTENT_ENCODING], "gzip");
        let tag = first.headers()[header::ETAG].clone();
        let second = app()
            .oneshot(
                Request::builder()
                    .uri("/style.css")
                    .header(header::IF_NONE_MATCH, tag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
    }

    #[test]
    fn snapshot_tag_tracks_visible_content_only() {
        use pocket_protocol::{App, Session};
        let snapshot = |text: &str, captured_at| Snapshot {
            session: Session {
                id: "window-1".into(),
                app: App::Terminal,
                title: "zsh".into(),
                detail: String::new(),
            },
            text: text.into(),
            captured_at,
            truncated: false,
        };
        assert_eq!(
            snapshot_tag(&snapshot("a", 1)),
            snapshot_tag(&snapshot("a", 2))
        );
        assert_ne!(
            snapshot_tag(&snapshot("a", 1)),
            snapshot_tag(&snapshot("b", 1))
        );
    }

    #[test]
    fn input_boundaries_allow_unicode_and_reject_raw_terminal_sequences() {
        let request = |text: &str| ActionRequest {
            expected_title: String::new(),
            id: None,
            action: Action::Text {
                text: text.to_owned(),
                enter: true,
            },
        };
        assert!(validate_action(&request("你好\nnext\tword")).is_ok());
        assert!(validate_action(&request("\u{1b}[31m")).is_err());
        assert!(validate_action(&request(&"a".repeat(8193))).is_err());
        assert!(validate_action(&request("")).is_err());
    }
}
