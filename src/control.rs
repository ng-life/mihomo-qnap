use axum::{
    Json, Router,
    extract::{Path as AxumPath, Query, State},
    http::{StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use futures_util::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use std::{convert::Infallible, time::Duration};
use tokio::fs;
use tokio_stream::{StreamExt, wrappers::BroadcastStream};

use crate::{
    AppState, KernelEvent, KernelState, MANAGER_VERSION, activate_profile, download_subscription,
    geodata::update_geodata_online,
    kernel_state_snapshot, now_millis,
    profiles::{
        ProfileMetaView, ProfileType, StoredProfile, compose_profile_yaml, default_name_for_url,
        generate_profile_id, load_index, read_profile_content, read_yaml_section,
        remove_profile_content, save_index, update_yaml_section, write_profile_content,
    },
    redact_yaml_secret, restart_active_profile, rollback_active_config, start_active_profile,
    stop_kernel, validate_raw_config, validate_source_url, validate_text_limit,
};

#[derive(Serialize)]
struct ControlErrorBody {
    error: String,
    message: String,
}

type ControlError = (StatusCode, Json<ControlErrorBody>);

fn control_err(status: StatusCode, message: impl Into<String>) -> ControlError {
    let text = message.into();
    (
        status,
        Json(ControlErrorBody {
            error: text.clone(),
            message: text,
        }),
    )
}

pub fn control_router() -> Router<AppState> {
    Router::new()
        .route("/health", get(control_health))
        .route("/info", get(control_info))
        .route("/kernel/status", get(kernel_status))
        .route("/kernel/start", post(kernel_start))
        .route("/kernel/stop", post(kernel_stop))
        .route("/kernel/restart", post(kernel_restart))
        .route("/kernel/rollback", post(kernel_rollback))
        .route("/kernel/recover", post(kernel_recover))
        .route("/kernel/logs", get(kernel_logs_sse))
        .route("/geo/update", post(geo_update))
        .route("/profiles", get(list_profiles).post(create_profile))
        .route("/profiles/import", post(import_profile))
        .route(
            "/profiles/{id}",
            get(get_profile).put(update_profile).delete(delete_profile),
        )
        .route("/profiles/{id}/duplicate", post(duplicate_profile))
        .route("/profiles/{id}/refresh", post(refresh_profile))
        .route(
            "/profiles/{id}/refresh-and-activate",
            post(refresh_and_activate_profile),
        )
        .route("/profiles/{id}/activate", post(activate_profile_route))
        .route("/profiles/{id}/validate", post(validate_profile_route))
        .route("/config", get(get_active_config).put(put_active_config))
        .route("/config/runtime", get(get_runtime_config))
        .route(
            "/config/section",
            get(get_config_section).put(put_config_section),
        )
}

#[derive(Serialize)]
struct OkResponse {
    ok: bool,
}

#[derive(Serialize)]
struct GeoUpdateResponse {
    ok: bool,
    files: Vec<&'static str>,
}

async fn control_health() -> Json<OkResponse> {
    Json(OkResponse { ok: true })
}

async fn geo_update(
    State(state): State<AppState>,
) -> Result<Json<GeoUpdateResponse>, ControlError> {
    let files = update_geodata_online(&state)
        .await
        .map_err(|error| control_err(StatusCode::BAD_GATEWAY, error))?;
    Ok(Json(GeoUpdateResponse { ok: true, files }))
}

#[derive(Serialize)]
struct PlatformInfo {
    os: &'static str,
    arch: &'static str,
}

#[derive(Serialize)]
struct KernelInfo {
    bundled: bool,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentInfo {
    has_agent: bool,
    version: &'static str,
    platform: PlatformInfo,
    kernel: KernelInfo,
    features: &'static [&'static str],
}

async fn control_info(State(state): State<AppState>) -> Json<AgentInfo> {
    let kernel_version = state.inner.kernel_version.read().await.clone();
    Json(AgentInfo {
        has_agent: true,
        version: MANAGER_VERSION,
        platform: PlatformInfo {
            os: "linux",
            arch: "x64",
        },
        kernel: KernelInfo {
            bundled: true,
            path: state.inner.mihomo_path.display().to_string(),
            version: kernel_version,
        },
        features: &[
            "profiles",
            "logs-sse",
            "kernel-control",
            "geo-assets",
            "runtime-config",
            "config-sections",
        ],
    })
}

async fn kernel_status(State(state): State<AppState>) -> Json<KernelState> {
    Json(kernel_state_snapshot(&state).await)
}

async fn kernel_start(State(state): State<AppState>) -> Result<Json<KernelState>, ControlError> {
    start_active_profile(&state)
        .await
        .map_err(|error| control_err(StatusCode::BAD_REQUEST, error))?;
    Ok(Json(kernel_state_snapshot(&state).await))
}

async fn kernel_stop(State(state): State<AppState>) -> Json<KernelState> {
    let _apply = state.inner.apply_lock.lock().await;
    stop_kernel(&state).await;
    Json(kernel_state_snapshot(&state).await)
}

async fn kernel_restart(State(state): State<AppState>) -> Result<Json<KernelState>, ControlError> {
    restart_active_profile(&state)
        .await
        .map_err(|error| control_err(StatusCode::BAD_REQUEST, error))?;
    Ok(Json(kernel_state_snapshot(&state).await))
}

async fn kernel_rollback(State(state): State<AppState>) -> Result<Json<KernelState>, ControlError> {
    match rollback_active_config(&state).await {
        Ok(true) => Ok(Json(kernel_state_snapshot(&state).await)),
        Ok(false) => Err(control_err(StatusCode::NOT_FOUND, "没有可回滚的备份配置")),
        Err(error) => Err(control_err(StatusCode::BAD_REQUEST, error)),
    }
}

async fn kernel_recover(State(state): State<AppState>) -> Result<Json<KernelState>, ControlError> {
    let _apply = state.inner.apply_lock.lock().await;
    stop_kernel(&state).await;
    let mut index = load_index(&state.inner.profiles_dir)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    index.active_id = None;
    save_index(&state.inner.profiles_dir, &index)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let _ = fs::remove_file(&state.inner.mode_path).await;
    let _ = fs::remove_file(&state.inner.source_url_path).await;
    *state.inner.last_error.write().await = None;
    let snapshot = kernel_state_snapshot(&state).await;
    state.broadcast_state(snapshot.clone());
    Ok(Json(snapshot))
}

async fn kernel_logs_sse(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.inner.event_tx.subscribe();
    let initial_state = kernel_state_snapshot(&state).await;
    let backlog = state.inner.log_buffer.read().await.clone();

    let mut initial_events: Vec<Result<Event, Infallible>> = Vec::with_capacity(backlog.len() + 1);
    if let Ok(payload) = serde_json::to_string(&KernelEvent::State(initial_state)) {
        initial_events.push(Ok(Event::default().data(payload)));
    }
    for line in backlog {
        if let Ok(payload) = serde_json::to_string(&KernelEvent::Log(line)) {
            initial_events.push(Ok(Event::default().data(payload)));
        }
    }

    let live_stream = BroadcastStream::new(rx).filter_map(|item| match item {
        Ok(event) => serde_json::to_string(&event)
            .ok()
            .map(|payload| Ok(Event::default().data(payload))),
        Err(_) => None,
    });

    let combined = stream::iter(initial_events).chain(live_stream);
    Sse::new(combined).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    )
}

async fn list_profiles(
    State(state): State<AppState>,
) -> Result<Json<Vec<ProfileMetaView>>, ControlError> {
    let index = load_index(&state.inner.profiles_dir)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let active_id = index.active_id.as_deref();
    let list = index
        .profiles
        .iter()
        .map(|item| item.to_view(active_id))
        .collect();
    Ok(Json(list))
}

#[derive(Deserialize)]
struct CreateProfileBody {
    name: String,
    content: Option<String>,
    #[serde(rename = "type")]
    profile_type: Option<String>,
}

async fn create_profile(
    State(state): State<AppState>,
    Json(body): Json<CreateProfileBody>,
) -> Result<Json<ProfileMetaView>, ControlError> {
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(control_err(StatusCode::BAD_REQUEST, "配置名称不能为空"));
    }
    let profile_type = match body.profile_type.as_deref() {
        None | Some("local") => ProfileType::Local,
        Some("merge") => ProfileType::Merge,
        Some("script") => {
            return Err(control_err(
                StatusCode::BAD_REQUEST,
                "当前 QNAP 环境不支持 JS 脚本覆写，请使用 YAML 合并覆写",
            ));
        }
        Some(other) => {
            return Err(control_err(
                StatusCode::BAD_REQUEST,
                format!("不支持的配置类型：{other}"),
            ));
        }
    };
    let content = body.content.unwrap_or_else(|| {
        if profile_type == ProfileType::Merge {
            "# YAML 合并覆写配置\n".into()
        } else {
            "mixed-port: 7893\nallow-lan: true\nmode: rule\nproxies: []\nproxy-groups: []\nrules:\n  - MATCH,DIRECT\n".into()
        }
    });
    validate_text_limit(&content).map_err(|error| control_err(StatusCode::BAD_REQUEST, error))?;

    let _apply = state.inner.apply_lock.lock().await;
    let mut index = load_index(&state.inner.profiles_dir)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let id = generate_profile_id()
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    write_profile_content(&state.inner.profiles_dir, &id, &content)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let stored = StoredProfile {
        id,
        name,
        enabled: if profile_type == ProfileType::Merge {
            Some(true)
        } else {
            None
        },
        profile_type,
        url: None,
        user_agent: None,
        update_interval: None,
        base_profile_id: None,
        updated_at: now_millis(),
        subscription_info: None,
    };
    let view = stored.to_view(index.active_id.as_deref());
    index.profiles.push(stored);
    save_index(&state.inner.profiles_dir, &index)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(view))
}

#[derive(Serialize)]
struct ProfileDetailResponse {
    meta: ProfileMetaView,
    content: String,
}

async fn get_profile(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ProfileDetailResponse>, ControlError> {
    let index = load_index(&state.inner.profiles_dir)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let Some(stored) = index.profiles.iter().find(|item| item.id == id) else {
        return Err(control_err(StatusCode::NOT_FOUND, "配置不存在"));
    };
    let content = read_profile_content(&state.inner.profiles_dir, &id)
        .await
        .map_err(|error| control_err(StatusCode::NOT_FOUND, error))?;
    Ok(Json(ProfileDetailResponse {
        meta: stored.to_view(index.active_id.as_deref()),
        content,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateProfileBody {
    name: Option<String>,
    content: Option<String>,
    enabled: Option<bool>,
    update_interval: Option<u64>,
}

async fn update_profile(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<UpdateProfileBody>,
) -> Result<Json<ProfileMetaView>, ControlError> {
    if let Some(content) = &body.content {
        validate_text_limit(content)
            .map_err(|error| control_err(StatusCode::BAD_REQUEST, error))?;
    }
    let _apply = state.inner.apply_lock.lock().await;
    let mut index = load_index(&state.inner.profiles_dir)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let active_id = index.active_id.clone();
    let Some(stored) = index.profiles.iter_mut().find(|item| item.id == id) else {
        return Err(control_err(StatusCode::NOT_FOUND, "配置不存在"));
    };
    if let Some(name) = body.name {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(control_err(StatusCode::BAD_REQUEST, "配置名称不能为空"));
        }
        stored.name = trimmed.to_string();
    }
    if let Some(enabled) = body.enabled {
        stored.enabled = Some(enabled);
    }
    if let Some(interval) = body.update_interval {
        stored.update_interval = Some(interval);
    }
    if let Some(content) = &body.content {
        write_profile_content(&state.inner.profiles_dir, &id, content)
            .await
            .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    }
    stored.updated_at = now_millis();
    let view = stored.to_view(active_id.as_deref());
    save_index(&state.inner.profiles_dir, &index)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(view))
}

async fn delete_profile(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, ControlError> {
    let _apply = state.inner.apply_lock.lock().await;
    let mut index = load_index(&state.inner.profiles_dir)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let before = index.profiles.len();
    index.profiles.retain(|item| item.id != id);
    if index.profiles.len() == before {
        return Err(control_err(StatusCode::NOT_FOUND, "配置不存在"));
    }
    if index.active_id.as_deref() == Some(id.as_str()) {
        index.active_id = None;
        stop_kernel(&state).await;
        let _ = fs::remove_file(&state.inner.mode_path).await;
        let _ = fs::remove_file(&state.inner.source_url_path).await;
    }
    remove_profile_content(&state.inner.profiles_dir, &id)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    save_index(&state.inner.profiles_dir, &index)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
struct DuplicateBody {
    name: Option<String>,
}

async fn duplicate_profile(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<DuplicateBody>>,
) -> Result<Json<ProfileMetaView>, ControlError> {
    let custom_name = body.and_then(|Json(inner)| inner.name);
    let _apply = state.inner.apply_lock.lock().await;
    let mut index = load_index(&state.inner.profiles_dir)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let Some(source) = index.profiles.iter().find(|item| item.id == id).cloned() else {
        return Err(control_err(StatusCode::NOT_FOUND, "配置不存在"));
    };
    let content = read_profile_content(&state.inner.profiles_dir, &id)
        .await
        .map_err(|error| control_err(StatusCode::NOT_FOUND, error))?;
    let new_id = generate_profile_id()
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    write_profile_content(&state.inner.profiles_dir, &new_id, &content)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let new_name = custom_name
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| format!("{} (副本)", source.name));
    let copy = StoredProfile {
        id: new_id,
        name: new_name,
        profile_type: if source.profile_type == ProfileType::Merge {
            ProfileType::Merge
        } else {
            ProfileType::Local
        },
        enabled: source.enabled,
        url: None,
        user_agent: None,
        update_interval: None,
        base_profile_id: source.base_profile_id,
        updated_at: now_millis(),
        subscription_info: None,
    };
    let view = copy.to_view(index.active_id.as_deref());
    index.profiles.push(copy);
    save_index(&state.inner.profiles_dir, &index)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(view))
}

#[derive(Deserialize)]
struct ImportProfileBody {
    url: String,
    name: Option<String>,
}

async fn import_profile(
    State(state): State<AppState>,
    Json(body): Json<ImportProfileBody>,
) -> Result<Json<ProfileMetaView>, ControlError> {
    let url = body.url.trim().to_string();
    validate_source_url(&url).map_err(|error| control_err(StatusCode::BAD_REQUEST, error))?;
    let fetched = download_subscription(&state, &url)
        .await
        .map_err(|error| control_err(StatusCode::BAD_REQUEST, error))?;
    let name = body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .or(fetched.suggested_name)
        .unwrap_or_else(|| default_name_for_url(&url));

    let _apply = state.inner.apply_lock.lock().await;
    let mut index = load_index(&state.inner.profiles_dir)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let id = generate_profile_id()
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    write_profile_content(&state.inner.profiles_dir, &id, &fetched.content)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let stored = StoredProfile {
        id,
        name,
        profile_type: ProfileType::Remote,
        enabled: None,
        url: Some(url),
        user_agent: Some("clash.meta".into()),
        update_interval: None,
        base_profile_id: None,
        updated_at: now_millis(),
        subscription_info: fetched.subscription_info,
    };
    let view = stored.to_view(index.active_id.as_deref());
    index.profiles.push(stored);
    save_index(&state.inner.profiles_dir, &index)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(view))
}

async fn refresh_profile_inner(
    state: &AppState,
    id: &str,
) -> Result<ProfileMetaView, ControlError> {
    let index = load_index(&state.inner.profiles_dir)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let Some(existing) = index.profiles.iter().find(|item| item.id == id) else {
        return Err(control_err(StatusCode::NOT_FOUND, "配置不存在"));
    };
    if existing.profile_type != ProfileType::Remote {
        return Err(control_err(
            StatusCode::BAD_REQUEST,
            "仅远程订阅配置支持刷新",
        ));
    }
    let Some(url) = existing.url.clone() else {
        return Err(control_err(StatusCode::BAD_REQUEST, "订阅 URL 不存在"));
    };
    let fetched = download_subscription(state, &url)
        .await
        .map_err(|error| control_err(StatusCode::BAD_REQUEST, error))?;

    let _apply = state.inner.apply_lock.lock().await;
    let mut index = load_index(&state.inner.profiles_dir)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let active_id = index.active_id.clone();
    let Some(stored) = index.profiles.iter_mut().find(|item| item.id == id) else {
        return Err(control_err(StatusCode::NOT_FOUND, "配置不存在"));
    };
    write_profile_content(&state.inner.profiles_dir, id, &fetched.content)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    stored.updated_at = now_millis();
    if fetched.subscription_info.is_some() {
        stored.subscription_info = fetched.subscription_info;
    }
    let view = stored.to_view(active_id.as_deref());
    save_index(&state.inner.profiles_dir, &index)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(view)
}

async fn refresh_profile(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ProfileMetaView>, ControlError> {
    Ok(Json(refresh_profile_inner(&state, &id).await?))
}

#[derive(Serialize)]
struct RefreshAndActivateResponse {
    meta: ProfileMetaView,
    kernel: KernelState,
}

async fn refresh_and_activate_profile(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<RefreshAndActivateResponse>, ControlError> {
    let mut meta = refresh_profile_inner(&state, &id).await?;
    activate_profile(&state, &id)
        .await
        .map_err(|error| control_err(StatusCode::BAD_REQUEST, error))?;
    meta.active = true;
    let kernel = kernel_state_snapshot(&state).await;
    Ok(Json(RefreshAndActivateResponse { meta, kernel }))
}

async fn activate_profile_route(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<KernelState>, ControlError> {
    activate_profile(&state, &id)
        .await
        .map_err(|error| control_err(StatusCode::BAD_REQUEST, error))?;
    Ok(Json(kernel_state_snapshot(&state).await))
}

#[derive(Serialize)]
struct ValidateResult {
    valid: bool,
    message: String,
}

async fn validate_profile_route(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ValidateResult>, ControlError> {
    let index = load_index(&state.inner.profiles_dir)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let Some(profile) = index.profiles.iter().find(|item| item.id == id) else {
        return Err(control_err(StatusCode::NOT_FOUND, "配置不存在"));
    };
    let yaml_text = if profile.profile_type == ProfileType::Merge {
        read_profile_content(&state.inner.profiles_dir, &id)
            .await
            .map_err(|error| control_err(StatusCode::NOT_FOUND, error))?
    } else {
        compose_profile_yaml(&state.inner.profiles_dir, &index, &id)
            .await
            .map_err(|error| control_err(StatusCode::BAD_REQUEST, error))?
    };
    match validate_raw_config(&state, &yaml_text).await {
        Ok(()) => Ok(Json(ValidateResult {
            valid: true,
            message: "配置检查通过".into(),
        })),
        Err(message) => Ok(Json(ValidateResult {
            valid: false,
            message,
        })),
    }
}

async fn get_active_config(State(state): State<AppState>) -> Result<Response, ControlError> {
    let index = load_index(&state.inner.profiles_dir)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let yaml = match index.active_id.as_deref() {
        Some(active_id) => read_profile_content(&state.inner.profiles_dir, active_id)
            .await
            .unwrap_or_default(),
        None => String::new(),
    };
    Ok((
        [
            (header::CONTENT_TYPE, "text/yaml; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        yaml,
    )
        .into_response())
}

#[derive(Deserialize)]
struct PutConfigBody {
    content: String,
}

async fn put_active_config(
    State(state): State<AppState>,
    Json(body): Json<PutConfigBody>,
) -> Result<Json<KernelState>, ControlError> {
    validate_text_limit(&body.content)
        .map_err(|error| control_err(StatusCode::BAD_REQUEST, error))?;
    let index = load_index(&state.inner.profiles_dir)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let Some(active_id) = index.active_id else {
        return Err(control_err(StatusCode::CONFLICT, "尚未激活任何配置"));
    };
    let previous = read_profile_content(&state.inner.profiles_dir, &active_id)
        .await
        .ok();
    write_profile_content(&state.inner.profiles_dir, &active_id, &body.content)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    if let Err(error) = activate_profile(&state, &active_id).await {
        if let Some(old_content) = previous {
            let _ =
                write_profile_content(&state.inner.profiles_dir, &active_id, &old_content).await;
        }
        return Err(control_err(StatusCode::BAD_REQUEST, error));
    }
    Ok(Json(kernel_state_snapshot(&state).await))
}

async fn get_runtime_config(State(state): State<AppState>) -> Result<Response, ControlError> {
    let content = match fs::read_to_string(&state.inner.config_path).await {
        Ok(raw) => redact_yaml_secret(&raw),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(control_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("无法读取运行配置：{error}"),
            ));
        }
    };
    Ok((
        [
            (header::CONTENT_TYPE, "text/yaml; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        content,
    )
        .into_response())
}

#[derive(Deserialize)]
struct SectionQuery {
    key: Option<String>,
}

async fn get_config_section(
    State(state): State<AppState>,
    Query(query): Query<SectionQuery>,
) -> Result<Json<serde_json::Value>, ControlError> {
    let key = query.key.unwrap_or_default();
    let index = load_index(&state.inner.profiles_dir)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let Some(active_id) = index.active_id else {
        return Ok(Json(serde_json::Value::Null));
    };
    let content = read_profile_content(&state.inner.profiles_dir, &active_id)
        .await
        .map_err(|error| control_err(StatusCode::NOT_FOUND, error))?;
    let value = read_yaml_section(&content, &key)
        .map_err(|error| control_err(StatusCode::BAD_REQUEST, error))?;
    Ok(Json(value))
}

#[derive(Deserialize)]
struct PutSectionBody {
    key: String,
    value: Option<serde_json::Value>,
    restart: Option<bool>,
}

async fn put_config_section(
    State(state): State<AppState>,
    Json(body): Json<PutSectionBody>,
) -> Result<Json<KernelState>, ControlError> {
    let index = load_index(&state.inner.profiles_dir)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let Some(active_id) = index.active_id else {
        return Err(control_err(StatusCode::CONFLICT, "尚未激活任何配置"));
    };
    let previous = read_profile_content(&state.inner.profiles_dir, &active_id)
        .await
        .map_err(|error| control_err(StatusCode::NOT_FOUND, error))?;
    let updated = update_yaml_section(&previous, &body.key, body.value)
        .map_err(|error| control_err(StatusCode::BAD_REQUEST, error))?;
    write_profile_content(&state.inner.profiles_dir, &active_id, &updated)
        .await
        .map_err(|error| control_err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    if body.restart == Some(false) {
        return Ok(Json(kernel_state_snapshot(&state).await));
    }
    if let Err(error) = activate_profile(&state, &active_id).await {
        let _ = write_profile_content(&state.inner.profiles_dir, &active_id, &previous).await;
        return Err(control_err(StatusCode::BAD_REQUEST, error));
    }
    Ok(Json(kernel_state_snapshot(&state).await))
}
