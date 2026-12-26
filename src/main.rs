mod control;
mod geodata;
mod profiles;
mod proxy;
mod qts_auth;

use axum::{
    Json, Router, ServiceExt,
    body::Bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{any, get, post, put},
};
use serde::Serialize;
use std::{
    collections::VecDeque,
    env,
    fs::{File, OpenOptions},
    io::{Read, Write},
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio::{
    fs,
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    sync::{Mutex, RwLock, broadcast},
};
use tower::Layer;

use crate::profiles::{
    ProfileType, StoredProfile, SubscriptionInfo, compose_profile_yaml, default_name_for_url,
    generate_profile_id, load_index, migrate_legacy_state_if_needed,
    parse_filename_from_disposition, parse_subscription_userinfo, read_profile_content, save_index,
    write_profile_content,
};
use crate::qts_auth::{QtsAuthChecker, QtsAuthOutcome};

pub const MAX_CONFIG_BYTES: usize = 8 * 1024 * 1024;
pub const MANAGER_VERSION: &str = env!("CARGO_PKG_VERSION");
const LOG_RING_CAPACITY: usize = 400;
const DEFAULT_QTS_AUTH_URLS: &str =
    "http://127.0.0.1:58080/cgi-bin/authLogin.cgi,http://127.0.0.1:8080/cgi-bin/authLogin.cgi";

#[derive(Clone)]
pub struct AppState {
    pub inner: Arc<Inner>,
}

pub struct Inner {
    pub data_dir: PathBuf,
    pub private_dir: PathBuf,
    pub profiles_dir: PathBuf,
    pub config_path: PathBuf,
    pub config_backup_path: PathBuf,
    pub mode_path: PathBuf,
    pub source_url_path: PathBuf,
    pub controller_secret_path: PathBuf,
    pub panel_token_path: PathBuf,
    pub manager_pid_path: PathBuf,
    pub kernel_pid_path: PathBuf,
    pub kernel_log_path: PathBuf,
    pub mihomo_path: PathBuf,
    pub ui_dir: PathBuf,
    pub controller_bind: SocketAddr,
    pub qts_auth: QtsAuthChecker,
    pub child: Mutex<Option<Child>>,
    pub apply_lock: Mutex<()>,
    pub last_error: RwLock<Option<String>>,
    pub last_exit_code: RwLock<Option<i32>>,
    pub kernel_version: RwLock<Option<String>>,
    pub started_at: AtomicU64,
    pub started_at_ms: AtomicU64,
    pub log_buffer: RwLock<VecDeque<KernelLogLine>>,
    pub event_tx: broadcast::Sender<KernelEvent>,
    pub client: reqwest::Client,
    pub proxy_client: reqwest::Client,
}

#[derive(Clone, Debug, Serialize)]
pub struct KernelLogLine {
    pub stream: &'static str,
    pub line: String,
    pub ts: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KernelState {
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub external_controller: String,
    pub secret: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum KernelEvent {
    Log(KernelLogLine),
    State(KernelState),
}

#[derive(Serialize)]
struct StatusResponse {
    configured: bool,
    running: bool,
    pid: Option<u32>,
    source_type: Option<String>,
    source_url_set: bool,
    dashboard_url: String,
    manager_version: &'static str,
    started_at: u64,
    last_error: Option<String>,
}

#[derive(Serialize)]
pub struct ApiMessage {
    pub ok: bool,
    pub message: String,
}

pub type ApiError = (StatusCode, Json<ApiMessage>);

pub struct DownloadedSubscription {
    pub content: String,
    pub subscription_info: Option<SubscriptionInfo>,
    pub suggested_name: Option<String>,
}

impl AppState {
    pub fn broadcast_state(&self, snapshot: KernelState) {
        let _ = self.inner.event_tx.send(KernelEvent::State(snapshot));
    }

    async fn push_log_line(&self, stream: &'static str, line: String) {
        let entry = KernelLogLine {
            stream,
            line,
            ts: now_millis(),
        };
        {
            let mut ring = self.inner.log_buffer.write().await;
            if ring.len() >= LOG_RING_CAPACITY {
                ring.pop_front();
            }
            ring.push_back(entry.clone());
        }
        let _ = self.inner.event_tx.send(KernelEvent::Log(entry));
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = env::args().collect();
    let data_dir = PathBuf::from(arg_value(&args, "--data-dir").unwrap_or_else(|| "./var".into()));
    let private_dir =
        PathBuf::from(arg_value(&args, "--private-dir").unwrap_or_else(|| "./var/private".into()));
    let mihomo_path =
        PathBuf::from(arg_value(&args, "--mihomo").unwrap_or_else(|| "./mihomo".into()));
    let ui_dir = PathBuf::from(arg_value(&args, "--ui-dir").unwrap_or_else(|| "./var/ui".into()));
    let listen = arg_value(&args, "--listen").unwrap_or_else(|| "127.0.0.1:9090".into());
    let controller_bind_text =
        arg_value(&args, "--controller-listen").unwrap_or_else(|| "127.0.0.1:9091".into());
    let qts_auth_urls: Vec<String> = arg_value(&args, "--qts-auth-url")
        .unwrap_or_else(|| DEFAULT_QTS_AUTH_URLS.into())
        .split(',')
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect();
    if qts_auth_urls.is_empty() {
        eprintln!("--qts-auth-url must specify at least one URL");
        std::process::exit(2);
    }
    let address: SocketAddr = parse_address(&listen, "--listen");
    let controller_bind: SocketAddr = parse_address(&controller_bind_text, "--controller-listen");
    if address.port() == controller_bind.port() {
        eprintln!("manager and controller ports must be different");
        std::process::exit(2);
    }

    let qts_auth = QtsAuthChecker::new(qts_auth_urls).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .unwrap_or_else(|error| {
            eprintln!("cannot create HTTP client: {error}");
            std::process::exit(1);
        });
    let proxy_client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap_or_else(|error| {
            eprintln!("cannot create proxy HTTP client: {error}");
            std::process::exit(1);
        });
    let (event_tx, _) = broadcast::channel(512);
    let state = AppState {
        inner: Arc::new(Inner {
            profiles_dir: private_dir.join("profiles"),
            config_path: private_dir.join("config.yaml"),
            config_backup_path: private_dir.join("config.yaml.bak"),
            mode_path: private_dir.join("source-mode.txt"),
            source_url_path: private_dir.join("source-url.txt"),
            controller_secret_path: private_dir.join("controller-secret.txt"),
            panel_token_path: private_dir.join("panel-token.txt"),
            manager_pid_path: private_dir.join("manager.pid"),
            kernel_pid_path: private_dir.join("kernel.pid"),
            kernel_log_path: private_dir.join("kernel.log"),
            data_dir,
            private_dir,
            mihomo_path,
            ui_dir,
            controller_bind,
            qts_auth,
            child: Mutex::new(None),
            apply_lock: Mutex::new(()),
            last_error: RwLock::new(None),
            last_exit_code: RwLock::new(None),
            kernel_version: RwLock::new(None),
            started_at: AtomicU64::new(0),
            started_at_ms: AtomicU64::new(0),
            log_buffer: RwLock::new(VecDeque::with_capacity(LOG_RING_CAPACITY)),
            event_tx,
            client,
            proxy_client,
        }),
    };

    if let Err(error) = initialize(&state).await {
        eprintln!("cannot initialize manager: {error}");
        std::process::exit(1);
    }

    let control_routes = Router::new()
        .nest("/api/control", control::control_router())
        .route("/clash", any(proxy::proxy_clash_root))
        .route("/clash/{*tail}", any(proxy::proxy_clash_path))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_qts_panel_session,
        ));

    let admin_routes = Router::new()
        .route("/", get(proxy::serve_ui_index))
        .route("/config.js", get(proxy::serve_config_js))
        .route("/api/status", get(status))
        .route("/api/config/text", put(update_text))
        .route("/api/config/url", put(update_url))
        .route("/api/restart", post(restart))
        .fallback(proxy::serve_ui_fallback)
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_qts_admin,
        ));

    let app = Router::new()
        .route("/healthz", get(health))
        .merge(control_routes)
        .merge(admin_routes)
        .with_state(state.clone());
    let service = middleware::from_fn(normalize_leading_slashes).layer(app);

    let listener = tokio::net::TcpListener::bind(address)
        .await
        .unwrap_or_else(|error| {
            eprintln!("cannot bind management server to {address}: {error}");
            std::process::exit(1);
        });
    let resume_state = state.clone();
    tokio::spawn(async move {
        resume_configured_kernel(&resume_state).await;
    });
    println!("Mihomo QNAP manager listening on http://{address}");
    if let Err(error) = axum::serve(listener, ServiceExt::<Request>::into_make_service(service))
        .with_graceful_shutdown(shutdown_signal(state.clone()))
        .await
    {
        eprintln!("management server error: {error}");
    }
}

async fn normalize_leading_slashes(mut request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if path.starts_with("//") {
        let normalized_path = format!("/{}", path.trim_start_matches('/'));
        let mut parts = request.uri().clone().into_parts();
        let path_and_query = match request.uri().query() {
            Some(query) => format!("{normalized_path}?{query}"),
            None => normalized_path,
        };
        if let Ok(pq) = path_and_query.parse() {
            parts.path_and_query = Some(pq);
            if let Ok(uri) = Uri::from_parts(parts) {
                *request.uri_mut() = uri;
            }
        }
    }
    next.run(request).await
}

fn parse_address(value: &str, argument: &str) -> SocketAddr {
    value.parse().unwrap_or_else(|error| {
        eprintln!("invalid {argument} address {value}: {error}");
        std::process::exit(2);
    })
}

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|item| item == name)
        .and_then(|position| args.get(position + 1))
        .cloned()
}

async fn initialize(state: &AppState) -> Result<(), String> {
    fs::create_dir_all(&state.inner.data_dir)
        .await
        .map_err(|error| format!("cannot create data directory: {error}"))?;
    fs::set_permissions(
        &state.inner.data_dir,
        std::fs::Permissions::from_mode(0o755),
    )
    .await
    .map_err(|error| format!("cannot set data directory permissions: {error}"))?;
    fs::create_dir_all(&state.inner.private_dir)
        .await
        .map_err(|error| format!("cannot create private directory: {error}"))?;
    fs::set_permissions(
        &state.inner.private_dir,
        std::fs::Permissions::from_mode(0o700),
    )
    .await
    .map_err(|error| format!("cannot protect private directory: {error}"))?;
    fs::create_dir_all(&state.inner.profiles_dir)
        .await
        .map_err(|error| format!("cannot create profiles directory: {error}"))?;
    fs::set_permissions(
        &state.inner.profiles_dir,
        std::fs::Permissions::from_mode(0o700),
    )
    .await
    .map_err(|error| format!("cannot protect profiles directory: {error}"))?;

    if !state.inner.mihomo_path.is_file() {
        return Err("mihomo executable is missing".into());
    }
    if !state.inner.ui_dir.join("index.html").is_file() {
        return Err("MetaCubeXD UI files are missing".into());
    }
    ensure_secret(&state.inner.controller_secret_path, "controller secret").await?;
    ensure_secret(&state.inner.panel_token_path, "panel token").await?;
    geodata::ensure_bundled_geodata(state, false).await?;
    migrate_legacy_state_if_needed(
        &state.inner.profiles_dir,
        &state.inner.config_path,
        &state.inner.mode_path,
        &state.inner.source_url_path,
    )
    .await?;
    if let Some(version) = detect_mihomo_version(&state.inner.mihomo_path).await {
        *state.inner.kernel_version.write().await = Some(version);
    }
    Ok(())
}

async fn detect_mihomo_version(mihomo_path: &Path) -> Option<String> {
    let output = Command::new(mihomo_path).arg("-v").output().await.ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .next()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
}

async fn ensure_secret(path: &Path, label: &str) -> Result<(), String> {
    if path.exists() {
        let secret = fs::read_to_string(path)
            .await
            .map_err(|error| format!("cannot read {label}: {error}"))?;
        if secret.trim().len() < 32 {
            return Err(format!("invalid {label}"));
        }
        fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .await
            .map_err(|error| format!("cannot protect {label}: {error}"))?;
        return Ok(());
    }
    write_private(path, format!("{}\n", random_hex(24)?).as_bytes()).await
}

pub async fn read_controller_secret(state: &AppState) -> Result<String, String> {
    fs::read_to_string(&state.inner.controller_secret_path)
        .await
        .map(|value| value.trim().to_string())
        .map_err(|_| "无法读取控制器密钥".into())
}

pub async fn read_panel_token(state: &AppState) -> Result<String, String> {
    fs::read_to_string(&state.inner.panel_token_path)
        .await
        .map(|value| value.trim().to_string())
        .map_err(|_| "无法读取面板访问令牌".into())
}

pub fn random_hex(byte_count: usize) -> Result<String, String> {
    let mut bytes = vec![0_u8; byte_count];
    File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(|error| format!("cannot read operating-system random source: {error}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub async fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, bytes)
        .await
        .map_err(|error| format!("cannot write {}: {error}", temporary.display()))?;
    fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))
        .await
        .map_err(|error| format!("cannot protect {}: {error}", temporary.display()))?;
    fs::rename(&temporary, path)
        .await
        .map_err(|error| format!("cannot replace {}: {error}", path.display()))
}

fn wants_html(request: &Request) -> bool {
    let path = request.uri().path();
    if path.starts_with("/api/") || path == "/config.js" || path.starts_with("/clash") {
        return false;
    }
    request
        .headers()
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|accept| accept.contains("text/html"))
}

fn qts_auth_rejected_response(status: StatusCode, as_html: bool) -> Response {
    let (title, detail) = if status == StatusCode::FORBIDDEN {
        (
            "需要 QNAP QTS 管理员权限",
            "当前登录的 QTS 账号不是管理员，请使用管理员账号登录 QTS 后台后重试。",
        )
    } else {
        (
            "请先登录 QNAP QTS 管理员后台",
            "检测到尚未登录 QTS 或登录会话已过期。请先在 QTS 后台登录管理员账号，然后刷新本页面或从 App Center 重新打开 Mihomo。",
        )
    };
    if as_html {
        let html = format!(
            r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>{title}</title><style>body{{margin:0;min-height:100vh;display:grid;place-items:center;font-family:-apple-system,BlinkMacSystemFont,"Segoe UI","Noto Sans SC",sans-serif;background:#0f172a;color:#e2e8f0}}main{{max-width:440px;margin:20px;padding:28px;border-radius:14px;background:#1e293b;border:1px solid #334155;box-shadow:0 16px 40px rgba(0,0,0,.35)}}h1{{margin:0 0 12px;font-size:20px}}p{{margin:0 0 20px;line-height:1.6;color:#cbd5e1;font-size:14px}}a{{display:inline-block;padding:10px 18px;border-radius:8px;background:#2563eb;color:#fff;text-decoration:none;font-weight:600;font-size:14px}}</style></head><body><main><h1>{title}</h1><p>{detail}</p><a href="/" target="_top">前往 QTS 登录</a></main></body></html>"#
        );
        return (
            status,
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (header::CONTENT_SECURITY_POLICY, "frame-ancestors 'self'"),
            ],
            Html(html),
        )
            .into_response();
    }
    (
        status,
        Json(ApiMessage {
            ok: false,
            message: title.into(),
        }),
    )
        .into_response()
}

async fn require_qts_admin(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    match state.inner.qts_auth.verify_headers(request.headers()).await {
        QtsAuthOutcome::Admin(_) => next.run(request).await,
        QtsAuthOutcome::NotAdmin => {
            qts_auth_rejected_response(StatusCode::FORBIDDEN, wants_html(&request))
        }
        QtsAuthOutcome::Unauthenticated => {
            qts_auth_rejected_response(StatusCode::UNAUTHORIZED, wants_html(&request))
        }
    }
}

async fn require_qts_panel_session(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    match state.inner.qts_auth.verify_headers(request.headers()).await {
        QtsAuthOutcome::Admin(_) => {}
        QtsAuthOutcome::NotAdmin => {
            return qts_auth_rejected_response(StatusCode::FORBIDDEN, false);
        }
        QtsAuthOutcome::Unauthenticated => {
            return qts_auth_rejected_response(StatusCode::UNAUTHORIZED, false);
        }
    }

    let path = request.uri().path();
    let method = request.method().clone();
    let is_mutation = !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS);
    let is_ws_upgrade = request
        .headers()
        .get(header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));

    // 1. Accept Bearer panel token (MetaCubeXD HTTP requests to /api/control/* and /clash/*)
    if let Some(auth) = request.headers().get(header::AUTHORIZATION)
        && verify_bearer_token(&state.inner.panel_token_path, auth).await
    {
        return next.run(request).await;
    }

    // 2. Accept ?token= panel token (SSE /api/control/kernel/logs and WebSocket /clash/*)
    let allow_query_token = !is_mutation && (path.ends_with("/kernel/logs") || is_ws_upgrade);
    if allow_query_token
        && let Some(token) = query_param(request.uri().query(), "token")
        && verify_raw_token(&state.inner.panel_token_path, &token).await
    {
        return next.run(request).await;
    }

    // 3. WebSocket upgrades always require the same-origin panel token to prevent CSWSH.
    if is_ws_upgrade {
        return (
            StatusCode::FORBIDDEN,
            Json(ApiMessage {
                ok: false,
                message: "缺少面板访问令牌".into(),
            }),
        )
            .into_response();
    }

    // 4. For direct QTS-authenticated HTTP calls without Bearer token, allow safe GET/HEAD
    //    and require X-Mihomo-QNAP: 1 on mutations to block CSRF.
    if is_mutation && require_mutation_header(request.headers()).is_err() {
        return (
            StatusCode::FORBIDDEN,
            Json(ApiMessage {
                ok: false,
                message: "缺少管理请求标记".into(),
            }),
        )
            .into_response();
    }

    next.run(request).await
}

fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    let query = query?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k.eq_ignore_ascii_case(key)
        {
            return Some(v.to_string());
        }
    }
    None
}

async fn verify_bearer_token(path: &Path, value: &HeaderValue) -> bool {
    let Ok(header_value) = value.to_str() else {
        return false;
    };
    let Some(token) = header_value.strip_prefix("Bearer ") else {
        return false;
    };
    verify_raw_token(path, token.trim()).await
}

async fn verify_raw_token(path: &Path, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let Ok(expected) = fs::read_to_string(path).await else {
        return false;
    };
    constant_time_eq(token.as_bytes(), expected.trim().as_bytes())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len() && bool::from(left.ct_eq(right))
}

fn require_mutation_header(headers: &HeaderMap) -> Result<(), ApiError> {
    if headers
        .get("x-mihomo-qnap")
        .and_then(|value| value.to_str().ok())
        == Some("1")
    {
        return Ok(());
    }
    Err((
        StatusCode::FORBIDDEN,
        Json(ApiMessage {
            ok: false,
            message: "缺少管理请求标记".into(),
        }),
    ))
}

async fn health() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

async fn status(State(state): State<AppState>) -> Result<Json<StatusResponse>, ApiError> {
    status_payload(&state)
        .await
        .map(Json)
        .map_err(internal_error)
}

async fn update_text(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<StatusResponse>, ApiError> {
    require_mutation_header(&headers)?;
    let raw = validate_body(body).map_err(bad_request)?;
    apply_legacy_raw_config(&state, &raw, "text", None)
        .await
        .map_err(bad_request)?;
    status_payload(&state)
        .await
        .map(Json)
        .map_err(internal_error)
}

async fn update_url(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<StatusResponse>, ApiError> {
    require_mutation_header(&headers)?;
    let url = validate_body(body).map_err(bad_request)?.trim().to_string();
    validate_source_url(&url).map_err(bad_request)?;
    let fetched = download_subscription(&state, &url)
        .await
        .map_err(bad_request)?;
    apply_legacy_raw_config(&state, &fetched.content, "url", Some(&url))
        .await
        .map_err(bad_request)?;
    status_payload(&state)
        .await
        .map(Json)
        .map_err(internal_error)
}

async fn restart(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<StatusResponse>, ApiError> {
    require_mutation_header(&headers)?;
    let mode = read_source_mode(&state).await.map_err(bad_request)?;
    match mode.as_deref() {
        Some("url") => {
            let url = fs::read_to_string(&state.inner.source_url_path)
                .await
                .map_err(|_| bad_request("订阅 URL 不存在".into()))?;
            let fetched = download_subscription(&state, url.trim())
                .await
                .map_err(bad_request)?;
            apply_legacy_raw_config(&state, &fetched.content, "url", Some(url.trim()))
                .await
                .map_err(bad_request)?;
        }
        Some("text") => restart_active_profile(&state).await.map_err(bad_request)?,
        _ => return Err(bad_request("请先提交配置文本或订阅 URL".into())),
    }
    status_payload(&state)
        .await
        .map(Json)
        .map_err(internal_error)
}

fn validate_body(body: Bytes) -> Result<String, String> {
    if body.is_empty() {
        return Err("内容不能为空".into());
    }
    if body.len() > MAX_CONFIG_BYTES {
        return Err("内容超过 8 MiB 限制".into());
    }
    String::from_utf8(body.to_vec()).map_err(|_| "内容必须是 UTF-8 文本".into())
}

pub fn validate_text_limit(text: &str) -> Result<(), String> {
    if text.len() > MAX_CONFIG_BYTES {
        return Err("内容超过 8 MiB 限制".into());
    }
    Ok(())
}

pub fn validate_source_url(value: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(value).map_err(|_| "请输入有效的订阅 URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("订阅 URL 只允许 http 或 https".into());
    }
    if url.host_str().is_none() {
        return Err("订阅 URL 缺少主机名".into());
    }
    Ok(())
}

pub async fn download_subscription(
    state: &AppState,
    url: &str,
) -> Result<DownloadedSubscription, String> {
    validate_source_url(url)?;
    let response = state
        .inner
        .client
        .get(url)
        .header(header::USER_AGENT, "clash.meta")
        .send()
        .await
        .map_err(|_| "无法下载订阅配置".to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "订阅服务器返回 HTTP {}",
            response.status().as_u16()
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_CONFIG_BYTES as u64)
    {
        return Err("订阅配置超过 8 MiB 限制".into());
    }
    let subscription_info = response
        .headers()
        .get("subscription-userinfo")
        .and_then(|value| value.to_str().ok())
        .and_then(parse_subscription_userinfo);
    let suggested_name = response
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_filename_from_disposition);
    let bytes = response
        .bytes()
        .await
        .map_err(|_| "读取订阅配置失败".to_string())?;
    let content = validate_body(bytes)?;
    Ok(DownloadedSubscription {
        content,
        subscription_info,
        suggested_name,
    })
}

pub async fn normalize_config(state: &AppState, raw: &str) -> Result<Vec<u8>, String> {
    let mut yaml: serde_yaml::Value =
        serde_yaml::from_str(raw).map_err(|error| format!("YAML 解析失败：{error}"))?;
    let mapping = yaml
        .as_mapping_mut()
        .ok_or_else(|| "Mihomo 配置顶层必须是 YAML 对象".to_string())?;
    let secret = read_controller_secret(state).await?;
    mapping.insert(
        serde_yaml::Value::String("external-controller".into()),
        serde_yaml::Value::String(state.inner.controller_bind.to_string()),
    );
    mapping.insert(
        serde_yaml::Value::String("external-ui".into()),
        serde_yaml::Value::String(state.inner.ui_dir.display().to_string()),
    );
    mapping.insert(
        serde_yaml::Value::String("secret".into()),
        serde_yaml::Value::String(secret),
    );
    serde_yaml::to_string(&yaml)
        .map(|value| value.into_bytes())
        .map_err(|error| format!("无法规范化配置：{error}"))
}

pub fn redact_yaml_secret(raw: &str) -> String {
    let Ok(mut yaml) = serde_yaml::from_str::<serde_yaml::Value>(raw) else {
        return raw.to_string();
    };
    if let Some(mapping) = yaml.as_mapping_mut() {
        let secret_key = serde_yaml::Value::String("secret".into());
        if mapping.contains_key(&secret_key) {
            mapping.insert(secret_key, serde_yaml::Value::String("***".into()));
        }
    }
    serde_yaml::to_string(&yaml).unwrap_or_else(|_| raw.to_string())
}

pub async fn validate_raw_config(state: &AppState, raw: &str) -> Result<(), String> {
    let normalized = normalize_config(state, raw).await?;
    let candidate = state
        .inner
        .private_dir
        .join(format!("config.validate-{}.yaml", random_hex(4)?));
    write_private(&candidate, &normalized).await?;
    let result = validate_candidate(state, &candidate).await;
    let _ = fs::remove_file(&candidate).await;
    result
}

async fn run_mihomo_test(state: &AppState, path: &Path) -> Result<(bool, String), String> {
    let output = Command::new(&state.inner.mihomo_path)
        .arg("-t")
        .arg("-d")
        .arg(&state.inner.data_dir)
        .arg("-f")
        .arg(path)
        .output()
        .await
        .map_err(|error| format!("无法执行 Mihomo 配置检查：{error}"))?;
    if output.status.success() {
        return Ok((true, String::new()));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let combined = if stderr.trim().is_empty() {
        stdout.into_owned()
    } else if stdout.trim().is_empty() {
        stderr.into_owned()
    } else {
        format!("{stderr}\n{stdout}")
    };
    Ok((false, combined))
}

async fn validate_candidate(state: &AppState, path: &Path) -> Result<(), String> {
    let _ = geodata::ensure_bundled_geodata(state, false).await;
    let (ok, mut output_text) = run_mihomo_test(state, path).await?;
    if ok {
        return Ok(());
    }
    if geodata::output_mentions_geo_error(&output_text)
        && state.inner.data_dir.join("geodata").is_dir()
    {
        let _ = geodata::ensure_bundled_geodata(state, true).await;
        let (retry_ok, retry_output) = run_mihomo_test(state, path).await?;
        if retry_ok {
            return Ok(());
        }
        output_text = retry_output;
    }
    let detail = output_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .take(6)
        .collect::<Vec<_>>()
        .join(" ");
    Err(if detail.is_empty() {
        "Mihomo 拒绝了该配置".into()
    } else {
        format!("Mihomo 配置检查失败：{detail}")
    })
}

async fn apply_legacy_raw_config(
    state: &AppState,
    raw: &str,
    mode: &str,
    source_url: Option<&str>,
) -> Result<(), String> {
    let _apply = state.inner.apply_lock.lock().await;
    let normalized = normalize_config(state, raw).await?;
    let candidate = state.inner.private_dir.join("config.yaml.candidate");
    write_private(&candidate, &normalized).await?;
    if let Err(error) = validate_candidate(state, &candidate).await {
        let _ = fs::remove_file(&candidate).await;
        return Err(error);
    }

    let mut index = load_index(&state.inner.profiles_dir).await?;
    let profile_id = if let Some(existing) = index.profiles.iter_mut().find(|item| {
        if mode == "url" {
            item.profile_type == ProfileType::Remote && item.url.as_deref() == source_url
        } else {
            item.id == "legacy-text"
        }
    }) {
        existing.updated_at = now_millis();
        existing.id.clone()
    } else {
        let id = if mode == "text" {
            "legacy-text".to_string()
        } else {
            generate_profile_id()?
        };
        let profile = StoredProfile {
            id: id.clone(),
            name: if mode == "url" {
                source_url
                    .map(default_name_for_url)
                    .unwrap_or_else(|| "远程订阅".into())
            } else {
                "本地配置".into()
            },
            profile_type: if mode == "url" {
                ProfileType::Remote
            } else {
                ProfileType::Local
            },
            enabled: None,
            url: source_url.map(ToOwned::to_owned),
            user_agent: if mode == "url" {
                Some("clash.meta".into())
            } else {
                None
            },
            update_interval: None,
            base_profile_id: None,
            updated_at: now_millis(),
            subscription_info: None,
        };
        index.profiles.push(profile);
        id
    };

    write_profile_content(&state.inner.profiles_dir, &profile_id, raw).await?;
    let old_active = index.active_id.clone();
    index.active_id = Some(profile_id);
    save_index(&state.inner.profiles_dir, &index).await?;

    let result = commit_and_restart_locked(state, &normalized, mode, source_url).await;
    let _ = fs::remove_file(&candidate).await;
    if result.is_err() {
        index.active_id = old_active;
        let _ = save_index(&state.inner.profiles_dir, &index).await;
    }
    result
}

pub async fn activate_profile(state: &AppState, id: &str) -> Result<(), String> {
    let _apply = state.inner.apply_lock.lock().await;
    let mut index = load_index(&state.inner.profiles_dir).await?;
    let Some(profile) = index.profiles.iter().find(|item| item.id == id).cloned() else {
        return Err("找不到指定的配置".into());
    };
    let composed = compose_profile_yaml(&state.inner.profiles_dir, &index, id).await?;
    let normalized = normalize_config(state, &composed).await?;
    let candidate = state.inner.private_dir.join("config.yaml.candidate");
    write_private(&candidate, &normalized).await?;
    if let Err(error) = validate_candidate(state, &candidate).await {
        let _ = fs::remove_file(&candidate).await;
        return Err(error);
    }

    let mode = if profile.profile_type == ProfileType::Remote {
        "url"
    } else {
        "text"
    };
    let source_url = profile.url.as_deref();
    let old_active = index.active_id.clone();
    index.active_id = Some(id.to_string());
    save_index(&state.inner.profiles_dir, &index).await?;

    let result = commit_and_restart_locked(state, &normalized, mode, source_url).await;
    let _ = fs::remove_file(&candidate).await;
    if result.is_err() {
        index.active_id = old_active;
        let _ = save_index(&state.inner.profiles_dir, &index).await;
    }
    result
}

async fn commit_and_restart_locked(
    state: &AppState,
    normalized: &[u8],
    mode: &str,
    source_url: Option<&str>,
) -> Result<(), String> {
    let old_config = fs::read(&state.inner.config_path).await.ok();
    let old_mode = fs::read(&state.inner.mode_path).await.ok();
    let old_url = fs::read(&state.inner.source_url_path).await.ok();

    stop_kernel(state).await;
    let commit_result: Result<(), String> = async {
        if let Some(prev) = old_config.as_deref() {
            write_private(&state.inner.config_backup_path, prev).await?;
        }
        write_private(&state.inner.config_path, normalized).await?;
        write_private(&state.inner.mode_path, format!("{mode}\n").as_bytes()).await?;
        if let Some(url) = source_url {
            write_private(&state.inner.source_url_path, format!("{url}\n").as_bytes()).await?;
        } else {
            match fs::remove_file(&state.inner.source_url_path).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("无法移除旧订阅 URL：{error}")),
            }
        }
        Ok(())
    }
    .await;

    if let Err(error) = commit_result {
        restore_file(&state.inner.config_path, old_config.as_deref()).await;
        restore_file(&state.inner.mode_path, old_mode.as_deref()).await;
        restore_file(&state.inner.source_url_path, old_url.as_deref()).await;
        if old_config.is_some() && old_mode.is_some() {
            let _ = start_kernel(state).await;
        }
        *state.inner.last_error.write().await = Some(error.clone());
        state.broadcast_state(kernel_state_snapshot(state).await);
        return Err(error);
    }

    match start_kernel(state).await {
        Ok(()) => {
            *state.inner.last_error.write().await = None;
            state.broadcast_state(kernel_state_snapshot(state).await);
            Ok(())
        }
        Err(error) => {
            restore_file(&state.inner.config_path, old_config.as_deref()).await;
            restore_file(&state.inner.mode_path, old_mode.as_deref()).await;
            restore_file(&state.inner.source_url_path, old_url.as_deref()).await;
            if old_config.is_some() && old_mode.is_some() {
                let _ = start_kernel(state).await;
            }
            *state.inner.last_error.write().await = Some(error.clone());
            state.broadcast_state(kernel_state_snapshot(state).await);
            Err(error)
        }
    }
}

async fn restore_file(path: &Path, content: Option<&[u8]>) {
    if let Some(bytes) = content {
        let _ = write_private(path, bytes).await;
    } else {
        let _ = fs::remove_file(path).await;
    }
}

pub async fn start_active_profile(state: &AppState) -> Result<(), String> {
    if is_kernel_running(state).await {
        return Ok(());
    }
    let index = load_index(&state.inner.profiles_dir).await?;
    if let Some(active_id) = index.active_id {
        return activate_profile(state, &active_id).await;
    }
    if state.inner.mode_path.exists() && state.inner.config_path.is_file() {
        let _apply = state.inner.apply_lock.lock().await;
        validate_candidate(state, &state.inner.config_path).await?;
        let res = start_kernel(state).await;
        if let Err(error) = &res {
            *state.inner.last_error.write().await = Some(error.clone());
        } else {
            *state.inner.last_error.write().await = None;
        }
        state.broadcast_state(kernel_state_snapshot(state).await);
        return res;
    }
    Err("请先在「配置」页面导入订阅 URL 或创建配置后再启动内核".into())
}

pub async fn restart_active_profile(state: &AppState) -> Result<(), String> {
    let index = load_index(&state.inner.profiles_dir).await?;
    if let Some(active_id) = index.active_id {
        return activate_profile(state, &active_id).await;
    }
    let _apply = state.inner.apply_lock.lock().await;
    if !state.inner.config_path.is_file() {
        return Err("保存的配置不存在".into());
    }
    validate_candidate(state, &state.inner.config_path).await?;
    stop_kernel(state).await;
    let result = start_kernel(state).await;
    if let Err(error) = &result {
        *state.inner.last_error.write().await = Some(error.clone());
    } else {
        *state.inner.last_error.write().await = None;
    }
    state.broadcast_state(kernel_state_snapshot(state).await);
    result
}

pub async fn rollback_active_config(state: &AppState) -> Result<bool, String> {
    let _apply = state.inner.apply_lock.lock().await;
    if !state.inner.config_backup_path.is_file() {
        return Ok(false);
    }
    let backup = fs::read(&state.inner.config_backup_path)
        .await
        .map_err(|error| format!("无法读取备份配置：{error}"))?;
    validate_candidate(state, &state.inner.config_backup_path).await?;
    stop_kernel(state).await;
    write_private(&state.inner.config_path, &backup).await?;
    start_kernel(state).await?;
    *state.inner.last_error.write().await = None;
    state.broadcast_state(kernel_state_snapshot(state).await);
    Ok(true)
}

async fn resume_configured_kernel(state: &AppState) {
    let index = load_index(&state.inner.profiles_dir).await.ok();
    if let Some(index) = index
        && let Some(active_id) = index.active_id
        && let Some(profile) = index.profiles.iter().find(|item| item.id == active_id)
    {
        let result = match profile.profile_type {
            ProfileType::Remote => match profile.url.as_deref() {
                Some(url) => {
                    let fetch_outcome = tokio::time::timeout(
                        Duration::from_secs(10),
                        download_subscription(state, url),
                    )
                    .await;
                    match fetch_outcome {
                        Ok(Ok(fetched)) => {
                            let previous_content =
                                read_profile_content(&state.inner.profiles_dir, &active_id)
                                    .await
                                    .ok();
                            let _ = write_profile_content(
                                &state.inner.profiles_dir,
                                &active_id,
                                &fetched.content,
                            )
                            .await;
                            match activate_profile(state, &active_id).await {
                                Ok(()) => Ok(()),
                                Err(activate_err) => {
                                    if let Some(old_content) = previous_content {
                                        let _ = write_profile_content(
                                            &state.inner.profiles_dir,
                                            &active_id,
                                            &old_content,
                                        )
                                        .await;
                                    }
                                    if state.inner.config_path.is_file() {
                                        let start_result = start_kernel(state).await;
                                        if start_result.is_ok() {
                                            *state.inner.last_error.write().await = Some(format!(
                                                "启动时订阅更新失败，已使用本地缓存配置启动：{activate_err}"
                                            ));
                                        }
                                        start_result
                                    } else {
                                        Err(activate_err)
                                    }
                                }
                            }
                        }
                        Ok(Err(download_error)) => {
                            resume_remote_fallback(state, &active_id, download_error).await
                        }
                        Err(_) => {
                            resume_remote_fallback(
                                state,
                                &active_id,
                                "订阅下载超时（10 秒）".into(),
                            )
                            .await
                        }
                    }
                }
                None => Err("订阅 URL 不存在".into()),
            },
            ProfileType::Local => {
                if read_profile_content(&state.inner.profiles_dir, &active_id)
                    .await
                    .is_ok()
                {
                    activate_profile(state, &active_id).await
                } else {
                    Err("保存的配置不存在".into())
                }
            }
            ProfileType::Merge => Ok(()),
        };
        if let Err(error) = result {
            *state.inner.last_error.write().await = Some(error);
        }
        state.broadcast_state(kernel_state_snapshot(state).await);
        return;
    }

    let mode = read_source_mode(state).await.ok().flatten();
    let result = match mode.as_deref() {
        Some("text") if state.inner.config_path.is_file() => {
            match validate_candidate(state, &state.inner.config_path).await {
                Ok(()) => start_kernel(state).await,
                Err(error) => Err(error),
            }
        }
        Some("url") => match fs::read_to_string(&state.inner.source_url_path).await {
            Ok(url) => {
                let fetch_outcome = tokio::time::timeout(
                    Duration::from_secs(10),
                    download_subscription(state, url.trim()),
                )
                .await;
                match fetch_outcome {
                    Ok(Ok(fetched)) => {
                        match apply_legacy_raw_config(
                            state,
                            &fetched.content,
                            "url",
                            Some(url.trim()),
                        )
                        .await
                        {
                            Ok(()) => Ok(()),
                            Err(apply_err) if state.inner.config_path.is_file() => {
                                let start_result = start_kernel(state).await;
                                if start_result.is_ok() {
                                    *state.inner.last_error.write().await = Some(format!(
                                        "启动时订阅更新失败，已使用本地缓存配置启动：{apply_err}"
                                    ));
                                }
                                start_result
                            }
                            Err(err) => Err(err),
                        }
                    }
                    Ok(Err(download_error)) if state.inner.config_path.is_file() => {
                        let start_result = start_kernel(state).await;
                        if start_result.is_ok() {
                            *state.inner.last_error.write().await = Some(format!(
                                "启动时订阅更新失败，已使用本地缓存配置启动：{download_error}"
                            ));
                        }
                        start_result
                    }
                    Err(_) if state.inner.config_path.is_file() => {
                        let start_result = start_kernel(state).await;
                        if start_result.is_ok() {
                            *state.inner.last_error.write().await = Some(
                                "启动时订阅更新失败，已使用本地缓存配置启动：订阅下载超时（10 秒）"
                                    .into(),
                            );
                        }
                        start_result
                    }
                    Ok(Err(error)) => Err(error),
                    Err(_) => Err("订阅下载超时（10 秒）".into()),
                }
            }
            Err(_) => Err("订阅 URL 文件不存在".into()),
        },
        _ => Ok(()),
    };
    if let Err(error) = result {
        *state.inner.last_error.write().await = Some(error);
    }
    state.broadcast_state(kernel_state_snapshot(state).await);
}

async fn resume_remote_fallback(
    state: &AppState,
    active_id: &str,
    download_error: String,
) -> Result<(), String> {
    let fallback_result = match activate_profile(state, active_id).await {
        Ok(()) => Ok(()),
        Err(activate_err) => {
            if state.inner.config_path.is_file() {
                start_kernel(state).await
            } else {
                Err(activate_err)
            }
        }
    };
    if fallback_result.is_ok() {
        *state.inner.last_error.write().await = Some(format!(
            "启动时订阅更新失败，已使用本地缓存配置启动：{download_error}"
        ));
    }
    fallback_result
}

async fn read_source_mode(state: &AppState) -> Result<Option<String>, String> {
    if !state.inner.mode_path.exists() {
        return Ok(None);
    }
    let mode = fs::read_to_string(&state.inner.mode_path)
        .await
        .map_err(|error| format!("无法读取配置来源：{error}"))?;
    let mode = mode.trim();
    if !matches!(mode, "text" | "url") {
        return Err("保存的配置来源无效".into());
    }
    Ok(Some(mode.into()))
}

async fn start_kernel(state: &AppState) -> Result<(), String> {
    if state.inner.child.lock().await.is_some() {
        return Ok(());
    }
    let _ = geodata::ensure_bundled_geodata(state, false).await;
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&state.inner.kernel_log_path)
        .map_err(|error| format!("无法打开 Mihomo 日志：{error}"))?;
    std::fs::set_permissions(
        &state.inner.kernel_log_path,
        std::fs::Permissions::from_mode(0o600),
    )
    .map_err(|error| format!("无法保护 Mihomo 日志：{error}"))?;
    let log_writer = Arc::new(std::sync::Mutex::new(log_file));

    let mut command = Command::new(&state.inner.mihomo_path);
    command
        .kill_on_drop(true)
        .arg("-d")
        .arg(&state.inner.data_dir)
        .arg("-f")
        .arg(&state.inner.config_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("无法启动 Mihomo：{error}"))?;
    let pid = child
        .id()
        .ok_or_else(|| "无法获得 Mihomo PID".to_string())?;
    if let Some(stdout) = child.stdout.take() {
        spawn_log_pump(state.clone(), stdout, "stdout", log_writer.clone());
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_log_pump(state.clone(), stderr, "stderr", log_writer);
    }

    write_private(&state.inner.kernel_pid_path, format!("{pid}\n").as_bytes()).await?;
    *state.inner.child.lock().await = Some(child);
    *state.inner.last_exit_code.write().await = None;

    for _ in 0..60 {
        let exited = {
            let mut guard = state.inner.child.lock().await;
            match guard.as_mut() {
                Some(child) => match child.try_wait() {
                    Ok(None) => None,
                    Ok(Some(status)) => {
                        *state.inner.last_exit_code.write().await = status.code();
                        Some(format!("Mihomo 启动时退出：{status}"))
                    }
                    Err(error) => Some(format!("无法检查 Mihomo 状态：{error}")),
                },
                None => Some("Mihomo 进程消失".into()),
            }
        };
        if let Some(error) = exited {
            stop_kernel(state).await;
            return Err(error);
        }
        if let Some(version) = controller_ready(state).await {
            if let Some(v) = version {
                *state.inner.kernel_version.write().await = Some(v);
            }
            state.inner.started_at.store(now(), Ordering::Relaxed);
            state
                .inner
                .started_at_ms
                .store(now_millis(), Ordering::Relaxed);
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    stop_kernel(state).await;
    Err("Mihomo 控制器在 15 秒内未就绪，请检查 kernel.log 和端口冲突".into())
}

fn spawn_log_pump<R>(
    state: AppState,
    reader: R,
    stream_name: &'static str,
    log_writer: Arc<std::sync::Mutex<File>>,
) where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(mut file) = log_writer.lock() {
                let _ = writeln!(file, "{line}");
            }
            state.push_log_line(stream_name, line).await;
        }
    });
}

async fn controller_ready(state: &AppState) -> Option<Option<String>> {
    let secret = read_controller_secret(state).await.ok()?;
    let url = format!(
        "http://127.0.0.1:{}/version",
        state.inner.controller_bind.port()
    );
    let response = state
        .inner
        .client
        .get(url)
        .bearer_auth(secret.trim())
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let bytes = response.bytes().await.ok()?;
    let version = serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|body| body.get("version")?.as_str().map(ToOwned::to_owned));
    Some(version)
}

pub async fn stop_kernel(state: &AppState) {
    let child = state.inner.child.lock().await.take();
    if let Some(mut child) = child {
        if let Some(pid) = child.id() {
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
            }
        }
        if tokio::time::timeout(Duration::from_secs(10), child.wait())
            .await
            .is_err()
        {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
    let _ = fs::remove_file(&state.inner.kernel_pid_path).await;
    state.inner.started_at.store(0, Ordering::Relaxed);
    state.inner.started_at_ms.store(0, Ordering::Relaxed);
    state.broadcast_state(kernel_state_snapshot(state).await);
}

pub async fn is_kernel_running(state: &AppState) -> bool {
    let mut guard = state.inner.child.lock().await;
    match guard.as_mut() {
        Some(child) => match child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                *guard = None;
                let _ = fs::remove_file(&state.inner.kernel_pid_path).await;
                state.inner.started_at.store(0, Ordering::Relaxed);
                state.inner.started_at_ms.store(0, Ordering::Relaxed);
                *state.inner.last_exit_code.write().await = status.code();
                *state.inner.last_error.write().await = Some(format!("Mihomo 已退出：{status}"));
                false
            }
            Err(_) => false,
        },
        None => false,
    }
}

pub async fn kernel_state_snapshot(state: &AppState) -> KernelState {
    let (running, pid) = {
        let mut guard = state.inner.child.lock().await;
        match guard.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(None) => (true, child.id()),
                Ok(Some(status)) => {
                    *guard = None;
                    let _ = fs::remove_file(&state.inner.kernel_pid_path).await;
                    state.inner.started_at.store(0, Ordering::Relaxed);
                    state.inner.started_at_ms.store(0, Ordering::Relaxed);
                    *state.inner.last_exit_code.write().await = status.code();
                    *state.inner.last_error.write().await =
                        Some(format!("Mihomo 已退出：{status}"));
                    (false, None)
                }
                Err(error) => {
                    *state.inner.last_error.write().await =
                        Some(format!("无法检查 Mihomo 状态：{error}"));
                    (false, None)
                }
            },
            None => (false, None),
        }
    };
    let last_error = state.inner.last_error.read().await.clone();
    let last_exit_code = *state.inner.last_exit_code.read().await;
    let status = if running {
        "running"
    } else if last_error.is_some() {
        "errored"
    } else {
        "stopped"
    };
    let started_ms = state.inner.started_at_ms.load(Ordering::Relaxed);
    KernelState {
        status,
        pid,
        started_at: if running && started_ms > 0 {
            Some(started_ms)
        } else {
            None
        },
        version: state.inner.kernel_version.read().await.clone(),
        external_controller: state.inner.controller_bind.to_string(),
        secret: String::new(),
        last_exit_code,
        last_error,
    }
}

async fn status_payload(state: &AppState) -> Result<StatusResponse, String> {
    let mode = read_source_mode(state).await?;
    let snapshot = kernel_state_snapshot(state).await;
    let running = snapshot.status == "running";
    Ok(StatusResponse {
        configured: mode.is_some() && state.inner.config_path.is_file(),
        running,
        pid: snapshot.pid,
        source_type: mode,
        source_url_set: state.inner.source_url_path.is_file(),
        dashboard_url: "./".to_string(),
        manager_version: MANAGER_VERSION,
        started_at: state.inner.started_at.load(Ordering::Relaxed),
        last_error: snapshot.last_error,
    })
}

async fn shutdown_signal(state: AppState) {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("install SIGTERM handler");
    tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = terminate.recv() => {} }
    stop_kernel(&state).await;
    let _ = fs::remove_file(&state.inner.manager_pid_path).await;
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn bad_request(message: String) -> ApiError {
    (
        StatusCode::BAD_REQUEST,
        Json(ApiMessage { ok: false, message }),
    )
}

fn internal_error(message: String) -> ApiError {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ApiMessage { ok: false, message }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::{
        deep_merge_yaml, parse_filename_from_disposition, parse_subscription_userinfo,
        read_yaml_section, redact_url, update_yaml_section, validate_profile_id,
    };
    use crate::proxy::strip_token_query;

    #[test]
    fn source_url_requires_http() {
        assert!(validate_source_url("https://example.com/config.yaml").is_ok());
        assert!(validate_source_url("file:///etc/passwd").is_err());
    }

    #[test]
    fn credentials_require_exact_match() {
        assert!(constant_time_eq(
            b"admin:0123456789abcdef",
            b"admin:0123456789abcdef"
        ));
        assert!(!constant_time_eq(b"admin:wrong", b"admin:0123456789abcdef"));
    }

    #[test]
    fn body_limits_are_enforced() {
        assert!(validate_body(Bytes::new()).is_err());
        assert!(validate_body(Bytes::from_static(b"mixed-port: 7890\n")).is_ok());
    }

    #[test]
    fn url_redaction_strips_query_and_credentials() {
        assert_eq!(
            redact_url("https://user:pass@sub.example.com/api/v1/client?token=secret123"),
            "https://sub.example.com/api/v1/client?***"
        );
        assert_eq!(
            redact_url("https://sub.example.com/config.yaml"),
            "https://sub.example.com/config.yaml"
        );
    }

    #[test]
    fn subscription_userinfo_parses_standard_headers() {
        let info = parse_subscription_userinfo(
            "upload=1024; download=2048; total=1048576; expire=1800000000",
        )
        .expect("should parse");
        assert_eq!(info.upload, 1024);
        assert_eq!(info.download, 2048);
        assert_eq!(info.total, 1048576);
        assert_eq!(info.expire, 1800000000);
    }

    #[test]
    fn content_disposition_parses_utf8_filename() {
        assert_eq!(
            parse_filename_from_disposition("attachment; filename*=UTF-8''%E6%9C%BA%E5%9C%BA.yaml")
                .as_deref(),
            Some("机场")
        );
        assert_eq!(
            parse_filename_from_disposition("attachment; filename=\"demo.yml\"").as_deref(),
            Some("demo")
        );
    }

    #[test]
    fn yaml_deep_merge_overrides_nested_keys() {
        let mut base: serde_yaml::Value =
            serde_yaml::from_str("mixed-port: 7890\ndns:\n  enable: true\n  listen: 0.0.0.0:53\n")
                .unwrap();
        let overlay: serde_yaml::Value =
            serde_yaml::from_str("dns:\n  listen: 127.0.0.1:1053\nmode: global\n").unwrap();
        deep_merge_yaml(&mut base, overlay);
        assert_eq!(base["mixed-port"].as_u64(), Some(7890));
        assert_eq!(base["mode"].as_str(), Some("global"));
        assert_eq!(base["dns"]["enable"].as_bool(), Some(true));
        assert_eq!(base["dns"]["listen"].as_str(), Some("127.0.0.1:1053"));
    }

    #[test]
    fn yaml_section_read_and_update() {
        let yaml = "mixed-port: 7890\ndns:\n  enable: true\n";
        let dns = read_yaml_section(yaml, "dns").unwrap();
        assert_eq!(dns["enable"], serde_json::json!(true));
        let updated = update_yaml_section(yaml, "mode", Some(serde_json::json!("rule"))).unwrap();
        assert_eq!(
            read_yaml_section(&updated, "mode").unwrap(),
            serde_json::json!("rule")
        );
    }

    #[test]
    fn runtime_yaml_secret_is_redacted() {
        let raw = "mixed-port: 7890\nsecret: super-secret-value\n";
        let redacted = redact_yaml_secret(raw);
        assert!(!redacted.contains("super-secret-value"));
        assert!(redacted.contains("***"));
    }

    #[test]
    fn token_query_stripping_preserves_other_params() {
        assert_eq!(
            strip_token_query(Some("level=info&token=abc&foo=bar")),
            "level=info&foo=bar"
        );
        assert_eq!(strip_token_query(Some("token=abc")), "");
    }

    #[test]
    fn profile_id_validation_blocks_traversal() {
        assert!(validate_profile_id("p-0123abcd").is_ok());
        assert!(validate_profile_id("../etc/passwd").is_err());
        assert!(validate_profile_id("").is_err());
    }

    #[test]
    fn qts_cookie_and_sid_validation() {
        use crate::qts_auth::{extract_nas_sid, is_valid_sid};

        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("foo=1; NAS_SID=abc123XYZ; lang=zh"),
        );
        assert_eq!(extract_nas_sid(&headers).as_deref(), Some("abc123XYZ"));
        assert!(is_valid_sid("abc123XYZ"));
        assert!(!is_valid_sid("bad&sid=1"));
        assert!(!is_valid_sid(""));
    }

    #[test]
    fn qts_auth_xml_parses_plain_and_cdata_responses() {
        use crate::qts_auth::parse_auth_login_xml;

        let cdata_admin = "<QDocRoot><authPassed><![CDATA[1]]></authPassed><username><![CDATA[admin]]></username><isAdmin><![CDATA[1]]></isAdmin></QDocRoot>";
        assert_eq!(
            parse_auth_login_xml(cdata_admin),
            Some(QtsAuthOutcome::Admin("admin".into()))
        );

        let plain_user = "<QDocRoot><authPassed>1</authPassed><username>guest</username><isAdmin>0</isAdmin></QDocRoot>";
        assert_eq!(
            parse_auth_login_xml(plain_user),
            Some(QtsAuthOutcome::NotAdmin)
        );

        let failed = "<QDocRoot><authPassed><![CDATA[0]]></authPassed></QDocRoot>";
        assert_eq!(
            parse_auth_login_xml(failed),
            Some(QtsAuthOutcome::Unauthenticated)
        );
        assert_eq!(parse_auth_login_xml("not xml"), None);
    }

    #[test]
    fn geodata_plausibility_check_validates_mmdb_and_dat() {
        let dir = std::env::temp_dir().join(format!(
            "mihomo-qnap-geo-test-{}-{}",
            std::process::id(),
            random_hex(4).unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let truncated = dir.join("truncated.metadb");
        std::fs::write(&truncated, b"truncated-partial").unwrap();
        assert!(!geodata::is_plausible_geo_file(&truncated, true));

        let fake_mmdb = dir.join("valid.metadb");
        let mut mmdb_bytes = vec![0_u8; 8192];
        mmdb_bytes.extend_from_slice(geodata::MMDB_MARKER);
        std::fs::write(&fake_mmdb, &mmdb_bytes).unwrap();
        assert!(geodata::is_plausible_geo_file(&fake_mmdb, true));

        let small_dat = dir.join("small.dat");
        std::fs::write(&small_dat, vec![0_u8; 1024]).unwrap();
        assert!(!geodata::is_plausible_geo_file(&small_dat, false));

        let valid_dat = dir.join("valid.dat");
        std::fs::write(&valid_dat, vec![0_u8; 70_000]).unwrap();
        assert!(geodata::is_plausible_geo_file(&valid_dat, false));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn geodata_seeding_heals_corrupted_file_and_cleans_shadow() {
        let root = std::env::temp_dir().join(format!(
            "mihomo-qnap-geo-seed-{}-{}",
            std::process::id(),
            random_hex(4).unwrap()
        ));
        let data_dir = root.join("var");
        let bundled_dir = data_dir.join("geodata");
        let private_dir = data_dir.join("private");
        std::fs::create_dir_all(&bundled_dir).unwrap();
        std::fs::create_dir_all(&private_dir).unwrap();

        let mut valid_mmdb = vec![1_u8; 8192];
        valid_mmdb.extend_from_slice(geodata::MMDB_MARKER);
        std::fs::write(bundled_dir.join("geoip.metadb"), &valid_mmdb).unwrap();
        std::fs::write(bundled_dir.join("SHA256SUMS"), "abc123  geoip.metadb\n").unwrap();

        // Simulate a truncated download and a stale Country.mmdb shadow file.
        std::fs::write(data_dir.join("geoip.metadb"), b"corrupt").unwrap();
        std::fs::write(data_dir.join("Country.mmdb"), b"stale-shadow").unwrap();

        geodata::ensure_bundled_geodata_in_dirs(&data_dir, &private_dir, false)
            .await
            .expect("seeding should succeed");

        assert!(geodata::is_plausible_geo_file(
            &data_dir.join("geoip.metadb"),
            true
        ));
        assert!(!data_dir.join("Country.mmdb").exists());
        assert!(private_dir.join("bundled-geodata.sha256").is_file());

        let _ = std::fs::remove_dir_all(&root);
    }
}
