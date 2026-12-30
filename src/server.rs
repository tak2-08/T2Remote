//! Three small web servers:
//! - HTTPS on the LAN: the phone app and signaling
//! - HTTP on the LAN: certificate installation guide only
//! - HTTP on 127.0.0.1: PC status page with the QR code and PIN

use std::{
    net::Ipv4Addr,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use axum::{
    extract::{
        Path,
        ws::{Message, WebSocket, WebSocketUpgrade},
        Request, State,
    },
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::{
    auth::{Auth, PairError},
    audio::Sound, auth, display, files, icons, input, pad, rtc, tray,
    video::Hub,
};

pub struct App {
    pub auth: Auth,
    pub hub: Arc<Hub>,
    pub sound: Arc<Sound>,
    pub files: files::Files,
    pub ip: Ipv4Addr,
    /// `ip:port` of the plain HTTP server.
    pub plain_host: String,
    pub ca_der: Vec<u8>,
    pub ca_fingerprint: String,
    pub app_url: String,
    pub setup_url: String,
    pub qr_svg: String,
    /// Bumped for every new session; older sessions stop when it changes.
    pub generation: watch::Sender<u64>,
    /// Which device the current session belongs to.
    pub device: Mutex<String>,
    /// Secret of the PC page, readable only by this Windows account.
    pub local_key: String,
    pub connected: AtomicU64,
}

impl App {
    fn bump(&self) -> u64 {
        self.generation.send_modify(|g| *g += 1);
        let current = *self.generation.borrow();
        input::set_session(current);
        current
    }

    /// A viewer takes over. File access survives only for the same device.
    fn new_session(&self, device: &str) {
        let mut last = self.device.lock().unwrap();
        self.bump();
        if *last != device {
            self.files.revoke();
            *last = device.to_string();
        }
    }

    /// The PC user ends the connection: nothing of it stays usable.
    pub fn disconnect(&self) {
        self.bump();
        self.files.revoke();
        display::reset();
    }
}

/// No page of ours may be framed by another site, or have its type guessed.
async fn protect(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::CONTENT_SECURITY_POLICY, "frame-ancestors 'none'"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        headers.insert(name, header::HeaderValue::from_static(value));
    }
    response
}

macro_rules! asset {
    ($path:literal, $mime:literal) => {
        get(|| async {
            (
                [
                    (header::CONTENT_TYPE, $mime),
                    (header::CACHE_CONTROL, "no-cache"),
                ],
                include_str!($path),
            )
        })
    };
}

fn common(router: Router<Arc<App>>) -> Router<Arc<App>> {
    router
        .route("/style.css", asset!("../web/style.css", "text/css; charset=utf-8"))
        .route("/fx.js", asset!("../web/fx.js", "text/javascript; charset=utf-8"))
        .route("/sha256.js", asset!("../web/sha256.js", "text/javascript; charset=utf-8"))
        .route("/icon-180.png", get(|| async { png(180) }))
        .route("/icon-192.png", get(|| async { png(192) }))
        .route("/icon-512.png", get(|| async { png(512) }))
}

fn png(size: u32) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "image/png")], icons::png(size))
}

fn client(router: Router<Arc<App>>) -> Router<Arc<App>> {
    common(router)
        .route("/", asset!("../web/index.html", "text/html; charset=utf-8"))
        .route("/app.js", asset!("../web/app.js", "text/javascript; charset=utf-8"))
        .route(
            "/manifest.webmanifest",
            asset!("../web/manifest.webmanifest", "application/manifest+json"),
        )
        .route("/touch.js", asset!("../web/touch.js", "text/javascript; charset=utf-8"))
        .route("/share.js", asset!("../web/share.js", "text/javascript; charset=utf-8"))
        .route("/game.js", asset!("../web/game.js", "text/javascript; charset=utf-8"))
        .route("/game.css", asset!("../web/game.css", "text/css; charset=utf-8"))
        .route("/files/list", get(files::list))
        .route("/files/get", get(files::download))
        .route("/files/put", axum::routing::put(files::upload))
        .route("/ws", get(upgrade))
}

/// Records which devices reached a page, to tell "never arrived" from "arrived".
async fn log_pages(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if path == "/" || path == "/t2remote-ca.cer" {
        let agent = request
            .headers()
            .get(header::USER_AGENT)
            .and_then(|h| h.to_str().ok())
            .unwrap_or("?");
        // The sender chooses this text: keep the log small.
        let agent: String = agent.chars().take(200).collect();
        crate::logfile::line(&format!("{} {path} {agent}", request.method()));
    }
    next.run(request).await
}

pub fn secure(app: Arc<App>) -> Router {
    client(Router::new())
        // The setup page calls this to see whether the certificate is trusted.
        .route("/ping", get(|| async { StatusCode::NO_CONTENT }))
        .layer(middleware::from_fn(log_pages))
        .layer(middleware::from_fn(protect))
        .with_state(app)
}

/// Plain HTTP on the LAN: the app itself (no certificate to install) and, at
/// /setup, the guide for those who prefer HTTPS.
pub fn plain(app: Arc<App>) -> Router {
    let host = app.plain_host.clone();
    client(Router::new())
        .route("/setup", get(setup_page))
        .route("/t2remote-ca.cer", get(ca_file))
        .layer(middleware::from_fn(log_pages))
        .layer(middleware::from_fn(protect))
        // Only our own address: a foreign site cannot point its name at us.
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let ok = request
                .headers()
                .get(header::HOST)
                .and_then(|h| h.to_str().ok())
                == Some(host.as_str());
            async move {
                if ok {
                    next.run(request).await
                } else {
                    StatusCode::FORBIDDEN.into_response()
                }
            }
        }))
        .with_state(app)
}
/// `dev` also serves the phone app on localhost, for testing without a phone.
pub fn local(app: Arc<App>, port: u16, dev: bool) -> Router {
    let router = if dev {
        client(Router::new()).route("/pc", get(pc_page))
    } else {
        common(Router::new()).route("/", get(pc_page))
    };
    router
        .route("/state", get(state))
        .route("/control/{action}", post(control))
        .layer(middleware::from_fn(protect))
        // Rejecting foreign Host headers stops DNS-rebinding sites from reading the PIN.
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let ok = request
                .headers()
                .get(header::HOST)
                .and_then(|h| h.to_str().ok())
                .is_some_and(|h| {
                    h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}")
                });
            async move {
                if ok {
                    next.run(request).await
                } else {
                    StatusCode::FORBIDDEN.into_response()
                }
            }
        }))
        .with_state(app)
}

async fn setup_page(State(app): State<Arc<App>>) -> Html<String> {
    Html(
        include_str!("../web/setup.html")
            .replace("{{APP_URL}}", &app.app_url)
            .replace("{{FINGERPRINT}}", &app.ca_fingerprint),
    )
}

async fn ca_file(State(app): State<Arc<App>>, headers: HeaderMap) -> impl IntoResponse {
    let mut response = (
        [(header::CONTENT_TYPE, "application/x-x509-ca-cert")],
        app.ca_der.clone(),
    )
        .into_response();
    // Android needs a saved file to install from Settings. Apple devices must
    // not get this, or the profile prompt may not appear.
    let android = headers
        .get(header::USER_AGENT)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|a| a.contains("Android"));
    if android {
        response.headers_mut().insert(
            header::CONTENT_DISPOSITION,
            header::HeaderValue::from_static("attachment; filename=\"t2remote-ca.cer\""),
        );
    }
    response
}
async fn pc_page(State(app): State<Arc<App>>) -> Html<String> {
    Html(
        include_str!("../web/pc.html")
            .replace("{{QR}}", &app.qr_svg)
            .replace("{{SETUP_URL}}", &app.setup_url)
            .replace("{{APP_URL}}", &app.app_url)
            .replace("{{FINGERPRINT}}", &app.ca_fingerprint),
    )
}

/// Loopback is shared by every account on the PC, so the page must show the
/// secret that only this account's files hold.
fn owner(app: &App, headers: &HeaderMap) -> bool {
    headers
        .get("x-t2key")
        .is_some_and(|k| k.as_bytes() == app.local_key.as_bytes())
}

async fn state(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if !owner(&app, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let share = app.files.config();
    Json(json!({
        "share": {"folders": share.folders, "home": share.home},
        "pin": app.auth.pin(),
        "connected": app.connected.load(Ordering::SeqCst) > 0,
        "autostart": tray::autostart(),
        "screen": {
            "installed": display::monitors().iter().any(|m| m.virtual_screen),
            "installable": tray::driver_folder().is_some(),
        },
        "pad": {"installed": pad::driver_installed(), "installable": tray::driver_folder().is_some()},
    }))
    .into_response()
}

/// Buttons on the PC page. The custom header also stops other web sites: it
/// needs a CORS preflight we never allow.
async fn control(
    State(app): State<Arc<App>>,
    Path(action): Path<String>,
    headers: HeaderMap,
) -> StatusCode {
    if !owner(&app, &headers) {
        return StatusCode::FORBIDDEN;
    }
    if action == "share-home" {
        app.files.toggle_home();
        return StatusCode::NO_CONTENT;
    }
    if let Some(index) = action.strip_prefix("unshare-").and_then(|n| n.parse().ok()) {
        app.files.remove_folder(index);
        return StatusCode::NO_CONTENT;
    }
    let action = match action.as_str() {
        "share-folder" => tray::Action::ShareFolder,
        "disconnect" => tray::Action::Disconnect,
        "restart" => tray::Action::Restart,
        "autostart" => tray::Action::Autostart,
        "quit" => tray::Action::Quit,
        "install-screen" => tray::Action::InstallScreen,
        "remove-screen" => tray::Action::RemoveScreen,
        "install-pad" => tray::Action::InstallPad,
        _ => return StatusCode::NOT_FOUND,
    };
    // Let this response leave before the process goes away.
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        tray::post(action);
    });
    StatusCode::NO_CONTENT
}

async fn upgrade(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    // Browsers always send Origin; it must be the page we served ourselves.
    let text = |name| headers.get(name).and_then(|v| v.to_str().ok());
    let same_origin = match (text(header::ORIGIN), text(header::HOST)) {
        (Some(origin), Some(host)) => origin
            .split_once("://")
            .is_some_and(|(_, rest)| rest == host),
        // HTTP/2 carries the authority outside the Host header.
        (Some(origin), None) => app.app_url.trim_end_matches('/') == origin,
        _ => false,
    };
    if !same_origin {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.max_message_size(64 * 1024)
        .on_upgrade(move |socket| session(app, socket))
}

async fn send(socket: &mut WebSocket, value: Value) -> bool {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .is_ok()
}

async fn receive(socket: &mut WebSocket) -> Option<Value> {
    loop {
        match socket.recv().await?.ok()? {
            Message::Text(text) => return serde_json::from_str(&text).ok(),
            Message::Close(_) => return None,
            _ => {}
        }
    }
}

/// Protocol: we send a challenge; `pair` or `auth` answers it; then one `offer`.
async fn session(app: Arc<App>, mut socket: WebSocket) {
    let nonce = app.auth.nonce();
    if !send(&mut socket, json!({"t": "hello", "nonce": nonce})).await {
        return;
    }
    let mut authorized = false;
    let mut device = String::new();
    while !authorized {
        let Ok(Some(message)) =
            tokio::time::timeout(Duration::from_secs(120), receive(&mut socket)).await
        else {
            return;
        };
        let reply = match message["t"].as_str() {
            Some("auth") => {
                let found = message["proof"]
                    .as_str()
                    .and_then(|p| app.auth.check(&nonce, p));
                authorized = found.is_some();
                device = found.unwrap_or_default();
                if authorized {
                    json!({"t": "ready"})
                } else {
                    json!({"t": "unpaired"})
                }
            }
            Some("pair") => match app.auth.pair(message["pin"].as_str().unwrap_or("")) {
                Ok(token) => {
                    authorized = true;
                    device = auth::device_id(&token);
                    crate::logfile::line("a new device was paired");
                    tray::post(tray::Action::Paired);
                    json!({"t": "ready", "token": token})
                }
                Err(PairError::Wrong) => json!({"t": "wrong"}),
                Err(PairError::Locked(left)) => json!({"t": "locked", "seconds": left.as_secs()}),
                Err(PairError::LockedNow(lock)) => {
                    crate::logfile::line(&format!(
                        "too many wrong PINs: locked for {} s",
                        lock.as_secs()
                    ));
                    tray::post(tray::Action::Locked);
                    json!({"t": "locked", "seconds": lock.as_secs()})
                }
            },            _ => return,
        };
        if !send(&mut socket, reply).await {
            return;
        }
    }

    let Some(message) = receive(&mut socket).await else {
        return;
    };
    let Some(offer) = message["sdp"].as_str() else {
        return;
    };
    app.new_session(&device);
    let mut stop = app.generation.subscribe();
    stop.mark_unchanged();
    let (pc, answer) = match rtc::answer(app.clone(), offer.to_owned(), stop.clone()).await {
        Ok(v) => v,
        Err(e) => {
            crate::logfile::line(&format!("webrtc setup failed: {e}"));
            send(&mut socket, json!({"t": "error"})).await;
            return;
        }
    };
    if send(&mut socket, json!({"t": "answer", "sdp": answer})).await {
        app.connected.fetch_add(1, Ordering::SeqCst);
        // The socket doubles as the session's lifetime.
        loop {
            tokio::select! {
                message = socket.recv() => match message {
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                },
                _ = stop.changed() => {
                    send(&mut socket, json!({"t": "replaced"})).await;
                    break;
                }
            }
        }
        app.connected.fetch_sub(1, Ordering::SeqCst);
    }
    let _ = pc.close().await;
}
