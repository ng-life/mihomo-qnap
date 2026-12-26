use serde::{Deserialize, Serialize};
use serde_yaml::Value as YamlValue;
use std::path::{Path, PathBuf};
use tokio::fs;

use crate::{now_millis, random_hex, write_private};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProfileType {
    Local,
    Remote,
    Merge,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubscriptionInfo {
    pub upload: u64,
    pub download: u64,
    pub total: u64,
    pub expire: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredProfile {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub profile_type: ProfileType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_interval: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_profile_id: Option<String>,
    pub updated_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription_info: Option<SubscriptionInfo>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileMetaView {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub profile_type: ProfileType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_interval: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_profile_id: Option<String>,
    pub updated_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription_info: Option<SubscriptionInfo>,
    pub active: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileIndex {
    pub active_id: Option<String>,
    pub profiles: Vec<StoredProfile>,
}

impl StoredProfile {
    pub fn to_view(&self, active_id: Option<&str>) -> ProfileMetaView {
        ProfileMetaView {
            id: self.id.clone(),
            name: self.name.clone(),
            profile_type: self.profile_type.clone(),
            enabled: self.enabled,
            url: self.url.as_deref().map(redact_url),
            user_agent: self.user_agent.clone(),
            update_interval: self.update_interval,
            base_profile_id: self.base_profile_id.clone(),
            updated_at: self.updated_at,
            subscription_info: self.subscription_info.clone(),
            active: active_id.is_some_and(|active| active == self.id),
        }
    }
}

pub fn redact_url(raw: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(raw) else {
        return "https://***".to_string();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    let had_query = url.query().is_some();
    url.set_query(None);
    url.set_fragment(None);
    if had_query {
        format!("{url}?***")
    } else {
        url.to_string()
    }
}

pub fn parse_subscription_userinfo(header: &str) -> Option<SubscriptionInfo> {
    let mut upload = None;
    let mut download = None;
    let mut total = None;
    let mut expire = None;
    for part in header.split(';') {
        let Some((key, value)) = part.trim().split_once('=') else {
            continue;
        };
        let Ok(parsed) = value.trim().parse::<u64>() else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "upload" => upload = Some(parsed),
            "download" => download = Some(parsed),
            "total" => total = Some(parsed),
            "expire" => expire = Some(parsed),
            _ => {}
        }
    }
    if upload.is_none() && download.is_none() && total.is_none() && expire.is_none() {
        return None;
    }
    Some(SubscriptionInfo {
        upload: upload.unwrap_or(0),
        download: download.unwrap_or(0),
        total: total.unwrap_or(0),
        expire: expire.unwrap_or(0),
    })
}

pub fn parse_filename_from_disposition(header: &str) -> Option<String> {
    for part in header.split(';') {
        let trimmed = part.trim();
        if let Some(rest) = trimmed.strip_prefix("filename*=") {
            let value = rest
                .split_once("''")
                .map(|(_, encoded)| encoded)
                .unwrap_or(rest)
                .trim_matches('"');
            let decoded = percent_decode(value);
            let cleaned = strip_yaml_ext(&decoded);
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        } else if let Some(rest) = trimmed.strip_prefix("filename=") {
            let cleaned = strip_yaml_ext(rest.trim_matches('"'));
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(byte) = u8::from_str_radix(hex_str, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn strip_yaml_ext(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(name)
        .trim();
    base.strip_suffix(".yaml")
        .or_else(|| base.strip_suffix(".yml"))
        .unwrap_or(base)
        .trim()
        .to_string()
}

pub fn default_name_for_url(raw_url: &str) -> String {
    reqwest::Url::parse(raw_url)
        .ok()
        .and_then(|url| url.host_str().map(ToOwned::to_owned))
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| "远程订阅".to_string())
}

pub fn validate_profile_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err("无效的配置 ID".into());
    }
    Ok(())
}

pub fn generate_profile_id() -> Result<String, String> {
    Ok(format!("p-{}", random_hex(8)?))
}

pub fn profile_index_path(profiles_dir: &Path) -> PathBuf {
    profiles_dir.join("index.json")
}

pub fn profile_file_path(profiles_dir: &Path, id: &str) -> Result<PathBuf, String> {
    validate_profile_id(id)?;
    Ok(profiles_dir.join(format!("{id}.yaml")))
}

pub async fn load_index(profiles_dir: &Path) -> Result<ProfileIndex, String> {
    let path = profile_index_path(profiles_dir);
    if !path.exists() {
        return Ok(ProfileIndex::default());
    }
    let raw = fs::read_to_string(&path)
        .await
        .map_err(|error| format!("无法读取配置索引：{error}"))?;
    serde_json::from_str(&raw).map_err(|error| format!("配置索引损坏：{error}"))
}

pub async fn save_index(profiles_dir: &Path, index: &ProfileIndex) -> Result<(), String> {
    let path = profile_index_path(profiles_dir);
    let bytes =
        serde_json::to_vec_pretty(index).map_err(|error| format!("无法序列化配置索引：{error}"))?;
    write_private(&path, &bytes).await
}

pub async fn read_profile_content(profiles_dir: &Path, id: &str) -> Result<String, String> {
    let path = profile_file_path(profiles_dir, id)?;
    fs::read_to_string(&path)
        .await
        .map_err(|_| "配置内容不存在".into())
}

pub async fn write_profile_content(
    profiles_dir: &Path,
    id: &str,
    content: &str,
) -> Result<(), String> {
    let path = profile_file_path(profiles_dir, id)?;
    write_private(&path, content.as_bytes()).await
}

pub async fn remove_profile_content(profiles_dir: &Path, id: &str) -> Result<(), String> {
    let path = profile_file_path(profiles_dir, id)?;
    match fs::remove_file(&path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("无法删除配置文件：{error}")),
    }
}

pub async fn compose_profile_yaml(
    profiles_dir: &Path,
    index: &ProfileIndex,
    base_id: &str,
) -> Result<String, String> {
    let base = index
        .profiles
        .iter()
        .find(|item| item.id == base_id)
        .ok_or_else(|| "找不到指定的配置".to_string())?;
    if base.profile_type == ProfileType::Merge {
        return Err("合并覆写配置不能单独激活".into());
    }
    let base_raw = read_profile_content(profiles_dir, base_id).await?;
    let mut merged: YamlValue =
        serde_yaml::from_str(&base_raw).map_err(|error| format!("YAML 解析失败：{error}"))?;
    if !merged.is_mapping() {
        return Err("Mihomo 配置顶层必须是 YAML 对象".into());
    }

    for overlay in &index.profiles {
        if overlay.profile_type != ProfileType::Merge {
            continue;
        }
        if overlay.enabled == Some(false) {
            continue;
        }
        if let Some(scope) = &overlay.base_profile_id
            && scope != base_id
        {
            continue;
        }
        let overlay_raw = read_profile_content(profiles_dir, &overlay.id).await?;
        if overlay_raw.trim().is_empty() {
            continue;
        }
        let overlay_yaml: YamlValue = serde_yaml::from_str(&overlay_raw)
            .map_err(|error| format!("覆写配置 {} YAML 解析失败：{error}", overlay.name))?;
        if overlay_yaml.is_null() {
            continue;
        }
        if !overlay_yaml.is_mapping() {
            return Err(format!("覆写配置 {} 顶层必须是 YAML 对象", overlay.name));
        }
        deep_merge_yaml(&mut merged, overlay_yaml);
    }

    serde_yaml::to_string(&merged).map_err(|error| format!("无法生成合并配置：{error}"))
}

pub fn deep_merge_yaml(target: &mut YamlValue, overlay: YamlValue) {
    match (target, overlay) {
        (YamlValue::Mapping(target_map), YamlValue::Mapping(overlay_map)) => {
            for (key, overlay_val) in overlay_map {
                if let Some(target_val) = target_map.get_mut(&key) {
                    deep_merge_yaml(target_val, overlay_val);
                } else {
                    target_map.insert(key, overlay_val);
                }
            }
        }
        (slot, overlay_val) => {
            *slot = overlay_val;
        }
    }
}

pub fn read_yaml_section(raw: &str, key: &str) -> Result<serde_json::Value, String> {
    if key.trim().is_empty() {
        return Ok(serde_json::Value::Null);
    }
    let yaml: YamlValue =
        serde_yaml::from_str(raw).map_err(|error| format!("YAML 解析失败：{error}"))?;
    let Some(mapping) = yaml.as_mapping() else {
        return Ok(serde_json::Value::Null);
    };
    let lookup = YamlValue::String(key.to_string());
    match mapping.get(&lookup) {
        Some(value) => {
            serde_json::to_value(value).map_err(|error| format!("无法转换配置段落：{error}"))
        }
        None => Ok(serde_json::Value::Null),
    }
}

pub fn update_yaml_section(
    raw: &str,
    key: &str,
    value: Option<serde_json::Value>,
) -> Result<String, String> {
    if key.trim().is_empty() {
        return Err("配置键不能为空".into());
    }
    let mut yaml: YamlValue = if raw.trim().is_empty() {
        YamlValue::Mapping(serde_yaml::Mapping::new())
    } else {
        serde_yaml::from_str(raw).map_err(|error| format!("YAML 解析失败：{error}"))?
    };
    let mapping = yaml
        .as_mapping_mut()
        .ok_or_else(|| "Mihomo 配置顶层必须是 YAML 对象".to_string())?;
    let yaml_key = YamlValue::String(key.to_string());
    match value {
        None | Some(serde_json::Value::Null) => {
            mapping.remove(&yaml_key);
        }
        Some(json_val) => {
            let yaml_val: YamlValue = serde_yaml::to_value(json_val)
                .map_err(|error| format!("无法序列化配置段落：{error}"))?;
            mapping.insert(yaml_key, yaml_val);
        }
    }
    serde_yaml::to_string(&yaml).map_err(|error| format!("无法生成配置 YAML：{error}"))
}

pub async fn migrate_legacy_state_if_needed(
    profiles_dir: &Path,
    config_path: &Path,
    mode_path: &Path,
    source_url_path: &Path,
) -> Result<(), String> {
    if profile_index_path(profiles_dir).exists() {
        return Ok(());
    }
    if !mode_path.exists() || !config_path.is_file() {
        return Ok(());
    }
    let mode = fs::read_to_string(mode_path)
        .await
        .map_err(|error| format!("无法读取旧版配置来源：{error}"))?;
    let mode = mode.trim();
    if !matches!(mode, "text" | "url") {
        return Ok(());
    }
    let content = fs::read_to_string(config_path)
        .await
        .map_err(|error| format!("无法读取旧版配置：{error}"))?;
    let (profile_type, name, url) = if mode == "url" {
        let saved_url = fs::read_to_string(source_url_path)
            .await
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let name = saved_url
            .as_deref()
            .map(default_name_for_url)
            .unwrap_or_else(|| "已迁移订阅".to_string());
        (ProfileType::Remote, name, saved_url)
    } else {
        (ProfileType::Local, "已迁移配置".to_string(), None)
    };
    let id = generate_profile_id()?;
    write_profile_content(profiles_dir, &id, &content).await?;
    let profile = StoredProfile {
        id: id.clone(),
        name,
        profile_type,
        enabled: None,
        url,
        user_agent: None,
        update_interval: None,
        base_profile_id: None,
        updated_at: now_millis(),
        subscription_info: None,
    };
    let index = ProfileIndex {
        active_id: Some(id),
        profiles: vec![profile],
    };
    save_index(profiles_dir, &index).await
}
