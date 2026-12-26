use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{
        FromRequestParts, Path as AxumPath, Request, State, WebSocketUpgrade,
        ws::{Message as AxumWsMessage, WebSocket},
    },
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use std::path::{Component, Path, PathBuf};
use tokio::fs;
use tokio_tungstenite::{connect_async, tungstenite::Message as UpstreamWsMessage};

use crate::{ApiMessage, AppState, is_kernel_running, read_controller_secret, read_panel_token};

pub async fn serve_config_js(State(state): State<AppState>) -> Response {
    let Ok(panel_token) = read_panel_token(&state).await else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "/* panel token unavailable */",
        )
            .into_response();
    };
    let has_active = crate::profiles::load_index(&state.inner.profiles_dir)
        .await
        .ok()
        .and_then(|idx| idx.active_id)
        .is_some();
    let token_json = serde_json::to_string(&panel_token).unwrap_or_else(|_| "\"\"".into());
    let script = format!(
        r#"(function () {{
  var base = new URL('.', window.location.href).href.replace(/\/$/, '');
  var clashUrl = base + '/clash';
  var controlBase = base + '/api/control';
  var token = {token_json};
  var hasActiveProfile = {has_active};
  window.__METACUBEXD_CONFIG__ = {{
    defaultBackendURL: clashUrl,
    controlToken: token,
    githubToken: ''
  }};
  window.metacubexd = {{
    control: {{
      base: controlBase,
      token: token
    }}
  }};
  try {{
    var MANAGED_ID = 'qnap-mihomo';
    var rawList = window.localStorage.getItem('endpointList');
    var list = [];
    if (rawList) {{
      var parsed = JSON.parse(rawList);
      if (Array.isArray(parsed)) list = parsed;
    }}
    var nextEntry = {{ id: MANAGED_ID, url: clashUrl, secret: token }};
    var idx = list.findIndex(function (item) {{ return item && item.id === MANAGED_ID; }});
    if (idx >= 0) {{
      list[idx] = nextEntry;
    }} else {{
      list.unshift(nextEntry);
    }}
    window.localStorage.setItem('endpointList', JSON.stringify(list));
    var selected = window.localStorage.getItem('selectedEndpoint');
    if (!selected || selected === MANAGED_ID) {{
      window.localStorage.setItem('selectedEndpoint', MANAGED_ID);
    }}
    if (!hasActiveProfile && (!window.location.hash || window.location.hash === '#' || window.location.hash === '#/')) {{
      window.location.hash = '#/profiles';
    }}
  }} catch (_err) {{}}
}})();
"#
    );
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                HeaderName::from_static("cross-origin-resource-policy"),
                "same-origin",
            ),
        ],
        script,
    )
        .into_response()
}

pub async fn serve_ui_index(State(state): State<AppState>) -> Response {
    serve_ui_file(&state.inner.ui_dir, "index.html").await
}

pub async fn serve_ui_fallback(State(state): State<AppState>, request: Request) -> Response {
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    }
    let path = request.uri().path().trim_start_matches('/');
    if path.is_empty() {
        return serve_ui_file(&state.inner.ui_dir, "index.html").await;
    }
    if path.starts_with("api/") || path == "api" || path.starts_with("clash/") || path == "clash" {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    }
    serve_ui_file(&state.inner.ui_dir, path).await
}

async fn serve_ui_file(ui_dir: &Path, relative: &str) -> Response {
    let Some(candidate) = safe_join(ui_dir, relative) else {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    };
    let bytes = match fs::read(&candidate).await {
        Ok(bytes) => bytes,
        Err(_) => return (StatusCode::NOT_FOUND, "Not found").into_response(),
    };
    let mime = content_type_for(&candidate);
    let is_immutable = relative.starts_with("_nuxt/");
    let cache = if is_immutable {
        "public, max-age=31536000, immutable"
    } else {
        "no-store"
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if relative == "index.html" {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("frame-ancestors 'self'"),
        );
    }
    (StatusCode::OK, headers, bytes).into_response()
}

pub fn safe_join(base: &Path, relative: &str) -> Option<PathBuf> {
    let rel_path = Path::new(relative);
    let mut resolved = base.to_path_buf();
    for component in rel_path.components() {
        match component {
            Component::Normal(part) => resolved.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if resolved.is_file() {
        Some(resolved)
    } else {
        None
    }
}

fn content_type_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("webmanifest") => "application/manifest+json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("txt") | Some("map") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

pub async fn proxy_clash_root(State(state): State<AppState>, request: Request) -> Response {
    proxy_clash_inner(state, "", request).await
}

pub async fn proxy_clash_path(
    State(state): State<AppState>,
    AxumPath(tail): AxumPath<String>,
    request: Request,
) -> Response {
    proxy_clash_inner(state, &tail, request).await
}

async fn proxy_clash_inner(state: AppState, tail: &str, request: Request) -> Response {
    if !is_kernel_running(&state).await {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ApiMessage {
                ok: false,
                message: "Mihomo 内核未运行".into(),
            }),
        )
            .into_response();
    }
    let Ok(secret) = read_controller_secret(&state).await else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiMessage {
                ok: false,
                message: "无法读取控制器密钥".into(),
            }),
        )
            .into_response();
    };
    let port = state.inner.controller_bind.port();
    let trimmed_tail = tail.trim_start_matches('/');
    let (mut parts, req_body) = request.into_parts();
    let filtered_query = strip_token_query(parts.uri.query());

    let is_ws = parts
        .headers
        .get(header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    if is_ws {
        match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
            Ok(ws_upgrade) => {
                let ws_url = build_upstream_ws_url(port, trimmed_tail, &filtered_query, &secret);
                return ws_upgrade
                    .on_upgrade(move |socket| bridge_websocket(socket, ws_url))
                    .into_response();
            }
            Err(rejection) => return rejection.into_response(),
        }
    }

    let body = match to_bytes(req_body, crate::MAX_CONFIG_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(ApiMessage {
                    ok: false,
                    message: "请求体超过限制".into(),
                }),
            )
                .into_response();
        }
    };

    let http_url = if filtered_query.is_empty() {
        format!("http://127.0.0.1:{port}/{trimmed_tail}")
    } else {
        format!("http://127.0.0.1:{port}/{trimmed_tail}?{filtered_query}")
    };

    let reqwest_method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes())
        .unwrap_or(reqwest::Method::GET);
    let mut upstream_req = state
        .inner
        .proxy_client
        .request(reqwest_method, &http_url)
        .bearer_auth(secret.trim());

    for name in [header::CONTENT_TYPE, header::ACCEPT] {
        if let Some(value) = parts.headers.get(&name)
            && let Ok(text) = value.to_str()
        {
            upstream_req = upstream_req.header(name.as_str(), text);
        }
    }
    if !body.is_empty() {
        upstream_req = upstream_req.body(body);
    }

    let upstream_resp = match upstream_req.send().await {
        Ok(resp) => resp,
        Err(_) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(ApiMessage {
                    ok: false,
                    message: "无法连接到 Mihomo 控制器".into(),
                }),
            )
                .into_response();
        }
    };

    let status =
        StatusCode::from_u16(upstream_resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut response_headers = HeaderMap::new();
    for (name, value) in upstream_resp.headers() {
        if matches!(
            *name,
            header::CONTENT_TYPE | header::CACHE_CONTROL | header::ETAG
        ) {
            response_headers.insert(name.clone(), value.clone());
        }
    }
    response_headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );

    let stream = upstream_resp.bytes_stream();
    let body = Body::from_stream(stream);
    (status, response_headers, body).into_response()
}

pub fn strip_token_query(query: Option<&str>) -> String {
    let Some(query) = query else {
        return String::new();
    };
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter(|pair| {
            let key = pair.split_once('=').map(|(k, _)| k).unwrap_or(pair);
            !key.eq_ignore_ascii_case("token")
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn build_upstream_ws_url(port: u16, tail: &str, filtered_query: &str, secret: &str) -> String {
    let secret = secret.trim();
    if filtered_query.is_empty() {
        format!("ws://127.0.0.1:{port}/{tail}?token={secret}")
    } else {
        format!("ws://127.0.0.1:{port}/{tail}?{filtered_query}&token={secret}")
    }
}

async fn bridge_websocket(client_ws: WebSocket, upstream_url: String) {
    let Ok((upstream_ws, _)) = connect_async(&upstream_url).await else {
        return;
    };
    let (mut client_tx, mut client_rx) = client_ws.split();
    let (mut upstream_tx, mut upstream_rx) = upstream_ws.split();

    let client_to_upstream = async {
        while let Some(Ok(msg)) = client_rx.next().await {
            let mapped = match msg {
                AxumWsMessage::Text(text) => UpstreamWsMessage::Text(text.to_string().into()),
                AxumWsMessage::Binary(bin) => UpstreamWsMessage::Binary(bin),
                AxumWsMessage::Ping(data) => UpstreamWsMessage::Ping(data),
                AxumWsMessage::Pong(data) => UpstreamWsMessage::Pong(data),
                AxumWsMessage::Close(_) => {
                    let _ = upstream_tx.send(UpstreamWsMessage::Close(None)).await;
                    break;
                }
            };
            if upstream_tx.send(mapped).await.is_err() {
                break;
            }
        }
    };

    let upstream_to_client = async {
        while let Some(Ok(msg)) = upstream_rx.next().await {
            let mapped = match msg {
                UpstreamWsMessage::Text(text) => AxumWsMessage::Text(text.to_string().into()),
                UpstreamWsMessage::Binary(bin) => AxumWsMessage::Binary(bin),
                UpstreamWsMessage::Ping(data) => AxumWsMessage::Ping(data),
                UpstreamWsMessage::Pong(data) => AxumWsMessage::Pong(data),
                UpstreamWsMessage::Close(_) => {
                    let _ = client_tx.send(AxumWsMessage::Close(None)).await;
                    break;
                }
                UpstreamWsMessage::Frame(_) => continue,
            };
            if client_tx.send(mapped).await.is_err() {
                break;
            }
        }
    };

    tokio::select! {
        _ = client_to_upstream => {},
        _ = upstream_to_client => {},
    }
}
