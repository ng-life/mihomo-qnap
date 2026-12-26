use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::fs;

use crate::{AppState, is_kernel_running, read_controller_secret, write_private};

pub const MMDB_MARKER: &[u8] = b"\xab\xcd\xefMaxMind.com";
const MIN_MMDB_BYTES: u64 = 4096;
const MMDB_TAIL_SCAN_BYTES: u64 = 131_072;
const MIN_DAT_BYTES: u64 = 65_536;
const MAX_GEO_DOWNLOAD_BYTES: usize = 64 * 1024 * 1024;
const GEO_MARKER_FILE: &str = "bundled-geodata.sha256";

pub const GEO_ASSETS: [(&str, &str, bool); 4] = [
    (
        "geoip.metadb",
        "https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest/geoip.metadb",
        true,
    ),
    (
        "geosite.dat",
        "https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest/geosite.dat",
        false,
    ),
    (
        "geoip.dat",
        "https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest/geoip.dat",
        false,
    ),
    (
        "ASN.mmdb",
        "https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest/GeoLite2-ASN.mmdb",
        true,
    ),
];

const KNOWN_GEO_NAMES_LOWER: [&str; 6] = [
    "country.mmdb",
    "geoip.db",
    "geoip.metadb",
    "geosite.dat",
    "geoip.dat",
    "asn.mmdb",
];

pub fn is_plausible_geo_file(path: &Path, is_mmdb: bool) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let Ok(metadata) = file.metadata() else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    let len = metadata.len();
    if !is_mmdb {
        return len >= MIN_DAT_BYTES;
    }
    if len < MIN_MMDB_BYTES {
        return false;
    }
    let scan_len = len.min(MMDB_TAIL_SCAN_BYTES);
    let start = len - scan_len;
    if file.seek(SeekFrom::Start(start)).is_err() {
        return false;
    }
    let mut tail = Vec::with_capacity(scan_len as usize);
    if file.read_to_end(&mut tail).is_err() {
        return false;
    }
    tail.windows(MMDB_MARKER.len())
        .any(|window| window == MMDB_MARKER)
}

pub fn output_mentions_geo_error(output: &str) -> bool {
    const PATTERNS: [&str; 7] = [
        "can't initial GeoIP",
        "can't download MMDB",
        "MMDB invalid",
        "GeoSite.dat",
        "GeoIP.dat",
        "ASN.mmdb",
        "ASN invalid",
    ];
    PATTERNS.iter().any(|pattern| output.contains(pattern))
}

pub async fn ensure_bundled_geodata(state: &AppState, force: bool) -> Result<(), String> {
    ensure_bundled_geodata_in_dirs(&state.inner.data_dir, &state.inner.private_dir, force).await
}

pub async fn ensure_bundled_geodata_in_dirs(
    data_dir: &Path,
    private_dir: &Path,
    force: bool,
) -> Result<(), String> {
    let bundled_dir = data_dir.join("geodata");
    if !bundled_dir.is_dir() {
        return Ok(());
    }

    let manifest_path = bundled_dir.join("SHA256SUMS");
    let marker_path = private_dir.join(GEO_MARKER_FILE);
    let bundled_manifest = fs::read_to_string(&manifest_path).await.ok();
    let recorded_manifest = fs::read_to_string(&marker_path).await.ok();
    let bundle_changed = match (&bundled_manifest, &recorded_manifest) {
        (Some(bundled), Some(recorded)) => bundled.trim() != recorded.trim(),
        (Some(_), None) => true,
        _ => false,
    };

    let canonical_names: [&str; 4] = GEO_ASSETS.map(|(name, _, _)| name);
    if let Ok(mut entries) = fs::read_dir(data_dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let entry_path = entry.path();
            let Ok(meta) = entry.metadata().await else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let Some(file_name) = entry_path.file_name().and_then(|v| v.to_str()) else {
                continue;
            };
            let lower = file_name.to_ascii_lowercase();
            if !KNOWN_GEO_NAMES_LOWER.contains(&lower.as_str()) {
                continue;
            }
            let is_canonical = canonical_names.contains(&file_name);
            if (force || bundle_changed) && !is_canonical {
                let _ = fs::remove_file(&entry_path).await;
                continue;
            }
            if matches!(lower.as_str(), "country.mmdb" | "geoip.db")
                && !is_plausible_geo_file(&entry_path, true)
            {
                let _ = fs::remove_file(&entry_path).await;
            }
        }
    }

    for (canonical_name, _url, is_mmdb) in GEO_ASSETS {
        let src = bundled_dir.join(canonical_name);
        if !src.is_file() {
            continue;
        }
        let dst = data_dir.join(canonical_name);
        if force || bundle_changed || !is_plausible_geo_file(&dst, is_mmdb) {
            copy_atomic_public(&src, &dst).await?;
        }
    }

    if (force || bundle_changed)
        && let Some(manifest) = bundled_manifest
    {
        write_private(&marker_path, manifest.as_bytes()).await?;
    }
    Ok(())
}

async fn copy_atomic_public(src: &Path, dst: &Path) -> Result<(), String> {
    let Some(parent) = dst.parent() else {
        return Err(format!("无效的目标路径：{}", dst.display()));
    };
    let Some(name) = dst.file_name().and_then(|v| v.to_str()) else {
        return Err(format!("无效的文件名：{}", dst.display()));
    };
    let tmp = parent.join(format!(".{name}.seed.tmp"));
    if let Err(error) = fs::copy(src, &tmp).await {
        let _ = fs::remove_file(&tmp).await;
        return Err(format!("无法复制内置 Geo 数据库 {name}：{error}"));
    }
    if let Err(error) = fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).await {
        let _ = fs::remove_file(&tmp).await;
        return Err(format!("无法设置 Geo 数据库权限 {name}：{error}"));
    }
    if let Err(error) = fs::rename(&tmp, dst).await {
        let _ = fs::remove_file(&tmp).await;
        return Err(format!("无法替换 Geo 数据库 {name}：{error}"));
    }
    Ok(())
}

pub async fn update_geodata_online(state: &AppState) -> Result<Vec<&'static str>, String> {
    let files: Vec<&'static str> = GEO_ASSETS.iter().map(|(name, _, _)| *name).collect();
    if is_kernel_running(state).await {
        let secret = read_controller_secret(state).await?;
        let url = format!(
            "http://127.0.0.1:{}/configs/geo",
            state.inner.controller_bind.port()
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(14))
            .no_proxy()
            .build()
            .map_err(|_| "无法创建本地控制器客户端".to_string())?;
        let response = client
            .post(url)
            .bearer_auth(secret.trim())
            .send()
            .await
            .map_err(|error| {
                format!(
                    "通过 Mihomo 更新 Geo 数据库失败（已保留现有内置数据库，不影响运行）：{error}"
                )
            })?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let detail = response
                .bytes()
                .await
                .ok()
                .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string())
                .unwrap_or_default();
            return Err(if detail.is_empty() {
                format!(
                    "通过 Mihomo 更新 Geo 数据库失败（HTTP {status}，已保留现有内置数据库，不影响运行）"
                )
            } else {
                format!(
                    "通过 Mihomo 更新 Geo 数据库失败（HTTP {status}：{detail}，已保留现有内置数据库，不影响运行）"
                )
            });
        }
        return Ok(files);
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(14))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(|error| format!("无法创建下载客户端：{error}"))?;

    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(GEO_ASSETS.len());
    let download_result: Result<(), String> = async {
        for (name, url, is_mmdb) in GEO_ASSETS {
            let tmp = state.inner.data_dir.join(format!(".{name}.update.tmp"));
            let dst = state.inner.data_dir.join(name);
            let response = client
                .get(url)
                .header(reqwest::header::USER_AGENT, "clash.meta")
                .send()
                .await
                .map_err(|error| format!("下载 {name} 失败：{error}"))?;
            if !response.status().is_success() {
                return Err(format!(
                    "下载 {name} 返回 HTTP {}",
                    response.status().as_u16()
                ));
            }
            if response
                .content_length()
                .is_some_and(|len| len > MAX_GEO_DOWNLOAD_BYTES as u64)
            {
                return Err(format!("{name} 超过大小限制"));
            }
            let bytes = response
                .bytes()
                .await
                .map_err(|error| format!("读取 {name} 失败：{error}"))?;
            if bytes.len() > MAX_GEO_DOWNLOAD_BYTES {
                return Err(format!("{name} 超过大小限制"));
            }
            fs::write(&tmp, &bytes)
                .await
                .map_err(|error| format!("写入临时文件 {name} 失败：{error}"))?;
            let _ = fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).await;
            if !is_plausible_geo_file(&tmp, is_mmdb) {
                let _ = fs::remove_file(&tmp).await;
                return Err(format!("校验 {name} 失败（文件不完整或格式无效）"));
            }
            staged.push((tmp, dst));
        }
        Ok(())
    }
    .await;

    if let Err(error) = download_result {
        for (tmp, _) in &staged {
            let _ = fs::remove_file(tmp).await;
        }
        for (name, _, _) in GEO_ASSETS {
            let _ = fs::remove_file(state.inner.data_dir.join(format!(".{name}.update.tmp"))).await;
        }
        return Err(format!(
            "直连更新 Geo 数据库失败（已保留内置数据库，可先启动内核后再更新）：{error}"
        ));
    }

    for (tmp, dst) in staged {
        if let Err(error) = fs::rename(&tmp, &dst).await {
            let _ = fs::remove_file(&tmp).await;
            return Err(format!("替换 {} 失败：{error}", dst.display()));
        }
    }
    Ok(files)
}
