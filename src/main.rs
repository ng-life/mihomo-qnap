use axum::{
    Json, Router,
    body::Bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post, put},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Serialize;
use std::{
    env,
    fs::{File, OpenOptions},
    io::Read,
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
    process::{Child, Command},
    sync::{Mutex, RwLock},
};

const INDEX_HTML: &str = include_str!("../shared/index.html");
const MAX_CONFIG_BYTES: usize = 8 * 1024 * 1024;
const MANAGER_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
struct AppState {
    inner: Arc<Inner>,
}

struct Inner {
    data_dir: PathBuf,
    private_dir: PathBuf,
    config_path: PathBuf,
    mode_path: PathBuf,
    source_url_path: PathBuf,
    admin_auth_path: PathBuf,
    controller_secret_path: PathBuf,
    manager_pid_path: PathBuf,
    kernel_pid_path: PathBuf,
    kernel_log_path: PathBuf,
    mihomo_path: PathBuf,
    ui_dir: PathBuf,
    controller_bind: SocketAddr,
    child: Mutex<Option<Child>>,
    apply_lock: Mutex<()>,
    last_error: RwLock<Option<String>>,
    started_at: AtomicU64,
    client: reqwest::Client,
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
struct ApiMessage {
    ok: bool,
    message: String,
}

type ApiError = (StatusCode, Json<ApiMessage>);

#[tokio::main]
async fn main() {
    let args: Vec<String> = env::args().collect();
    let data_dir = PathBuf::from(arg_value(&args, "--data-dir").unwrap_or_else(|| "./var".into()));
    let private_dir =
        PathBuf::from(arg_value(&args, "--private-dir").unwrap_or_else(|| "./var/private".into()));
    let mihomo_path =
        PathBuf::from(arg_value(&args, "--mihomo").unwrap_or_else(|| "./mihomo".into()));
    let ui_dir = PathBuf::from(arg_value(&args, "--ui-dir").unwrap_or_else(|| "./var/ui".into()));
    let listen = arg_value(&args, "--listen").unwrap_or_else(|| "0.0.0.0:9090".into());
    let controller_bind_text =
        arg_value(&args, "--controller-listen").unwrap_or_else(|| "0.0.0.0:9091".into());
    let address: SocketAddr = parse_address(&listen, "--listen");
    let controller_bind: SocketAddr = parse_address(&controller_bind_text, "--controller-listen");
    if address.port() == controller_bind.port() {
        eprintln!("manager and controller ports must be different");
        std::process::exit(2);
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .unwrap_or_else(|error| {
            eprintln!("cannot create HTTP client: {error}");
            std::process::exit(1);
        });
    let state = AppState {
        inner: Arc::new(Inner {
            config_path: private_dir.join("config.yaml"),
            mode_path: private_dir.join("source-mode.txt"),
            source_url_path: private_dir.join("source-url.txt"),
            admin_auth_path: private_dir.join("admin-auth.txt"),
            controller_secret_path: private_dir.join("controller-secret.txt"),
            manager_pid_path: private_dir.join("manager.pid"),
            kernel_pid_path: private_dir.join("kernel.pid"),
            kernel_log_path: private_dir.join("kernel.log"),
            data_dir,
            private_dir,
            mihomo_path,
            ui_dir,
            controller_bind,
            child: Mutex::new(None),
            apply_lock: Mutex::new(()),
            last_error: RwLock::new(None),
            started_at: AtomicU64::new(0),
            client,
        }),
    };

    if let Err(error) = initialize(&state).await {
        eprintln!("cannot initialize manager: {error}");
        std::process::exit(1);
    }
    resume_configured_kernel(&state).await;

    let protected = Router::new()
        .route("/", get(index))
        .route("/favicon.ico", get(favicon))
        .route("/api/status", get(status))
        .route("/api/config/text", put(update_text))
        .route("/api/config/url", put(update_url))
        .route("/api/restart", post(restart))
        .fallback(not_found)
        .route_layer(middleware::from_fn_with_state(state.clone(), require_admin));
    let app = Router::new()
        .route("/healthz", get(health))
        .merge(protected)
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .unwrap_or_else(|error| {
            eprintln!("cannot bind management server to {address}: {error}");
            std::process::exit(1);
        });
    println!("Mihomo QNAP manager listening on http://{address}");
    if let Err(error) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal(state.clone()))
        .await
    {
        eprintln!("management server error: {error}");
    }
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
    if !state.inner.mihomo_path.is_file() {
        return Err("mihomo executable is missing".into());
    }
    if !state.inner.ui_dir.join("index.html").is_file() {
        return Err("Zashboard files are missing".into());
    }
    ensure_admin_auth(&state.inner.admin_auth_path).await?;
    ensure_secret(&state.inner.controller_secret_path).await?;
    Ok(())
}

async fn ensure_admin_auth(path: &Path) -> Result<(), String> {
    if path.exists() {
        let value = fs::read_to_string(path)
            .await
            .map_err(|error| format!("cannot read admin auth: {error}"))?;
        let Some((username, password)) = value.trim_end().split_once(':') else {
            return Err("invalid admin auth file".into());
        };
        if username.is_empty() || password.len() < 32 {
            return Err("invalid admin auth credentials".into());
        }
        fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .await
            .map_err(|error| format!("cannot protect admin auth: {error}"))?;
        return Ok(());
    }
    write_private(path, format!("admin:{}\n", random_hex(24)?).as_bytes()).await
}

async fn ensure_secret(path: &Path) -> Result<(), String> {
    if path.exists() {
        let secret = fs::read_to_string(path)
            .await
            .map_err(|error| format!("cannot read controller secret: {error}"))?;
        if secret.trim().len() < 32 {
            return Err("invalid controller secret".into());
        }
        fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .await
            .map_err(|error| format!("cannot protect controller secret: {error}"))?;
        return Ok(());
    }
    write_private(path, format!("{}\n", random_hex(24)?).as_bytes()).await
}

fn random_hex(byte_count: usize) -> Result<String, String> {
    let mut bytes = vec![0_u8; byte_count];
    File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(|error| format!("cannot read operating-system random source: {error}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

async fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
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

async fn require_admin(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let authorized = match request.headers().get(header::AUTHORIZATION) {
        Some(value) => verify_basic_auth(&state.inner.admin_auth_path, value).await,
        None => false,
    };
    if authorized {
        return next.run(request).await;
    }
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Basic realm=\"Mihomo QNAP\"")],
        "Authentication required",
    )
        .into_response()
}

async fn verify_basic_auth(path: &Path, value: &HeaderValue) -> bool {
    let Ok(header_value) = value.to_str() else {
        return false;
    };
    let Some(encoded) = header_value.strip_prefix("Basic ") else {
        return false;
    };
    let Ok(decoded) = STANDARD.decode(encoded) else {
        return false;
    };
    let Ok(received) = std::str::from_utf8(&decoded) else {
        return false;
    };
    let Ok(expected) = fs::read_to_string(path).await else {
        return false;
    };
    constant_time_eq(received.as_bytes(), expected.trim_end().as_bytes())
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

async fn index() -> impl IntoResponse {
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'self'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'self'",
            ),
        ],
        Html(INDEX_HTML),
    )
}

async fn favicon() -> impl IntoResponse {
    StatusCode::NO_CONTENT
}
async fn not_found() -> impl IntoResponse {
    (StatusCode::NOT_FOUND, "Not found")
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
    apply_raw_config(&state, &raw, "text", None)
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
    let raw = download_config(&state, &url).await.map_err(bad_request)?;
    apply_raw_config(&state, &raw, "url", Some(&url))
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
            let raw = download_config(&state, url.trim())
                .await
                .map_err(bad_request)?;
            apply_raw_config(&state, &raw, "url", Some(url.trim()))
                .await
                .map_err(bad_request)?;
        }
        Some("text") => restart_existing(&state).await.map_err(bad_request)?,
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

fn validate_source_url(value: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(value).map_err(|_| "请输入有效的订阅 URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("订阅 URL 只允许 http 或 https".into());
    }
    if url.host_str().is_none() {
        return Err("订阅 URL 缺少主机名".into());
    }
    Ok(())
}

async fn download_config(state: &AppState, url: &str) -> Result<String, String> {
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
    let bytes = response
        .bytes()
        .await
        .map_err(|_| "读取订阅配置失败".to_string())?;
    validate_body(bytes)
}

async fn normalize_config(state: &AppState, raw: &str) -> Result<Vec<u8>, String> {
    let mut yaml: serde_yaml::Value =
        serde_yaml::from_str(raw).map_err(|error| format!("YAML 解析失败：{error}"))?;
    let mapping = yaml
        .as_mapping_mut()
        .ok_or_else(|| "Mihomo 配置顶层必须是 YAML 对象".to_string())?;
    let secret = fs::read_to_string(&state.inner.controller_secret_path)
        .await
        .map_err(|_| "无法读取控制器密钥".to_string())?;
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
        serde_yaml::Value::String(secret.trim().into()),
    );
    serde_yaml::to_string(&yaml)
        .map(|value| value.into_bytes())
        .map_err(|error| format!("无法规范化配置：{error}"))
}

async fn validate_candidate(state: &AppState, path: &Path) -> Result<(), String> {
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
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr);
    let detail = detail.lines().take(6).collect::<Vec<_>>().join(" ");
    Err(if detail.is_empty() {
        "Mihomo 拒绝了该配置".into()
    } else {
        format!("Mihomo 配置检查失败：{detail}")
    })
}

async fn apply_raw_config(
    state: &AppState,
    raw: &str,
    mode: &str,
    source_url: Option<&str>,
) -> Result<(), String> {
    let _apply = state.inner.apply_lock.lock().await;
    let normalized = normalize_config(state, raw).await?;
    let candidate = state.inner.data_dir.join("config.yaml.candidate");
    write_private(&candidate, &normalized).await?;
    if let Err(error) = validate_candidate(state, &candidate).await {
        let _ = fs::remove_file(&candidate).await;
        return Err(error);
    }
    let old_config = fs::read(&state.inner.config_path).await.ok();
    let old_mode = fs::read(&state.inner.mode_path).await.ok();
    let old_url = fs::read(&state.inner.source_url_path).await.ok();
    stop_kernel(state).await;
    let commit_result: Result<(), String> = async {
        write_private(&state.inner.config_path, &normalized).await?;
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
    let _ = fs::remove_file(&candidate).await;
    if let Err(error) = commit_result {
        restore_file(&state.inner.config_path, old_config.as_deref()).await;
        restore_file(&state.inner.mode_path, old_mode.as_deref()).await;
        restore_file(&state.inner.source_url_path, old_url.as_deref()).await;
        if old_config.is_some() && old_mode.is_some() {
            let _ = start_kernel(state).await;
        }
        *state.inner.last_error.write().await = Some(error.clone());
        return Err(error);
    }
    match start_kernel(state).await {
        Ok(()) => {
            *state.inner.last_error.write().await = None;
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

async fn restart_existing(state: &AppState) -> Result<(), String> {
    let _apply = state.inner.apply_lock.lock().await;
    if !state.inner.config_path.is_file() {
        return Err("保存的配置不存在".into());
    }
    validate_candidate(state, &state.inner.config_path).await?;
    stop_kernel(state).await;
    let result = start_kernel(state).await;
    if let Err(error) = &result {
        *state.inner.last_error.write().await = Some(error.clone());
    }
    result
}

async fn resume_configured_kernel(state: &AppState) {
    let mode = read_source_mode(state).await.ok().flatten();
    let result = match mode.as_deref() {
        Some("text") if state.inner.config_path.is_file() => {
            match validate_candidate(state, &state.inner.config_path).await {
                Ok(()) => start_kernel(state).await,
                Err(error) => Err(error),
            }
        }
        Some("url") => match fs::read_to_string(&state.inner.source_url_path).await {
            Ok(url) => match download_config(state, url.trim()).await {
                Ok(raw) => apply_raw_config(state, &raw, "url", Some(url.trim())).await,
                Err(download_error) if state.inner.config_path.is_file() => {
                    let start_result = start_kernel(state).await;
                    if start_result.is_ok() {
                        *state.inner.last_error.write().await =
                            Some(format!("订阅刷新失败，已使用缓存配置：{download_error}"));
                    }
                    start_result
                }
                Err(error) => Err(error),
            },
            Err(_) => Err("订阅 URL 文件不存在".into()),
        },
        _ => Ok(()),
    };
    if let Err(error) = result {
        *state.inner.last_error.write().await = Some(error);
    }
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
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&state.inner.kernel_log_path)
        .map_err(|error| format!("无法打开 Mihomo 日志：{error}"))?;
    std::fs::set_permissions(
        &state.inner.kernel_log_path,
        std::fs::Permissions::from_mode(0o600),
    )
    .map_err(|error| format!("无法保护 Mihomo 日志：{error}"))?;
    let stderr = log
        .try_clone()
        .map_err(|error| format!("无法复制日志句柄：{error}"))?;
    let mut command = Command::new(&state.inner.mihomo_path);
    command
        .kill_on_drop(true)
        .arg("-d")
        .arg(&state.inner.data_dir)
        .arg("-f")
        .arg(&state.inner.config_path)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(stderr));
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command
        .spawn()
        .map_err(|error| format!("无法启动 Mihomo：{error}"))?;
    let pid = child
        .id()
        .ok_or_else(|| "无法获得 Mihomo PID".to_string())?;
    write_private(&state.inner.kernel_pid_path, format!("{pid}\n").as_bytes()).await?;
    *state.inner.child.lock().await = Some(child);
    for _ in 0..60 {
        let exited = {
            let mut guard = state.inner.child.lock().await;
            match guard.as_mut() {
                Some(child) => match child.try_wait() {
                    Ok(None) => None,
                    Ok(Some(status)) => Some(format!("Mihomo 启动时退出：{status}")),
                    Err(error) => Some(format!("无法检查 Mihomo 状态：{error}")),
                },
                None => Some("Mihomo 进程消失".into()),
            }
        };
        if let Some(error) = exited {
            stop_kernel(state).await;
            return Err(error);
        }
        if controller_ready(state).await {
            state.inner.started_at.store(now(), Ordering::Relaxed);
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    stop_kernel(state).await;
    Err("Mihomo 控制器在 15 秒内未就绪，请检查 kernel.log 和端口冲突".into())
}

async fn controller_ready(state: &AppState) -> bool {
    let Ok(secret) = fs::read_to_string(&state.inner.controller_secret_path).await else {
        return false;
    };
    let url = format!(
        "http://127.0.0.1:{}/version",
        state.inner.controller_bind.port()
    );
    state
        .inner
        .client
        .get(url)
        .bearer_auth(secret.trim())
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

async fn stop_kernel(state: &AppState) {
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
}

async fn status_payload(state: &AppState) -> Result<StatusResponse, String> {
    let mode = read_source_mode(state).await?;
    let (running, pid) = {
        let mut guard = state.inner.child.lock().await;
        match guard.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(None) => (true, child.id()),
                Ok(Some(status)) => {
                    *guard = None;
                    let _ = fs::remove_file(&state.inner.kernel_pid_path).await;
                    *state.inner.last_error.write().await =
                        Some(format!("Mihomo 已退出：{status}"));
                    (false, None)
                }
                Err(error) => return Err(format!("无法检查 Mihomo 状态：{error}")),
            },
            None => (false, None),
        }
    };
    Ok(StatusResponse {
        configured: mode.is_some() && state.inner.config_path.is_file(),
        running,
        pid,
        source_type: mode,
        source_url_set: state.inner.source_url_path.is_file(),
        dashboard_url: format!("http://NAS-IP:{}/ui/", state.inner.controller_bind.port()),
        manager_version: MANAGER_VERSION,
        started_at: state.inner.started_at.load(Ordering::Relaxed),
        last_error: state.inner.last_error.read().await.clone(),
    })
}

async fn shutdown_signal(state: AppState) {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("install SIGTERM handler");
    tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = terminate.recv() => {} }
    stop_kernel(&state).await;
    let _ = fs::remove_file(&state.inner.manager_pid_path).await;
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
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
}
