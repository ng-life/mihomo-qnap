use axum::http::{HeaderMap, header};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const CACHE_TTL: Duration = Duration::from_secs(30);
const MAX_CACHED_SESSIONS: usize = 256;
const MAX_SID_LEN: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QtsAuthOutcome {
    Admin(String),
    NotAdmin,
    Unauthenticated,
}

#[derive(Clone)]
struct CachedSession {
    outcome: QtsAuthOutcome,
    expires_at: Instant,
}

pub struct QtsAuthChecker {
    urls: Vec<String>,
    client: reqwest::Client,
    cache: Mutex<HashMap<String, CachedSession>>,
}

impl QtsAuthChecker {
    pub fn new(urls: Vec<String>) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|error| format!("cannot create QTS auth HTTP client: {error}"))?;
        Ok(Self {
            urls,
            client,
            cache: Mutex::new(HashMap::new()),
        })
    }

    pub async fn verify_headers(&self, headers: &HeaderMap) -> QtsAuthOutcome {
        let Some(sid) = extract_nas_sid(headers) else {
            return QtsAuthOutcome::Unauthenticated;
        };
        self.verify_sid(&sid).await
    }

    pub async fn verify_sid(&self, sid: &str) -> QtsAuthOutcome {
        if !is_valid_sid(sid) {
            return QtsAuthOutcome::Unauthenticated;
        }
        let now = Instant::now();
        {
            let cache = self.cache.lock().await;
            if let Some(entry) = cache.get(sid)
                && now < entry.expires_at
            {
                return entry.outcome.clone();
            }
        }

        let Some(outcome) = self.query_qts(sid).await else {
            // Do not cache transient local communication errors with QTS.
            return QtsAuthOutcome::Unauthenticated;
        };

        let mut cache = self.cache.lock().await;
        if cache.len() >= MAX_CACHED_SESSIONS {
            cache.retain(|_, entry| now < entry.expires_at);
            if cache.len() >= MAX_CACHED_SESSIONS {
                cache.clear();
            }
        }
        cache.insert(
            sid.to_string(),
            CachedSession {
                outcome: outcome.clone(),
                expires_at: now + CACHE_TTL,
            },
        );
        outcome
    }

    async fn query_qts(&self, sid: &str) -> Option<QtsAuthOutcome> {
        for base_url in &self.urls {
            let trimmed = base_url.trim();
            if trimmed.is_empty() {
                continue;
            }
            let sep = if trimmed.contains('?') { '&' } else { '?' };
            let url = format!("{trimmed}{sep}sid={sid}");
            let Ok(response) = self.client.get(&url).send().await else {
                continue;
            };
            if !response.status().is_success() {
                continue;
            }
            let Ok(bytes) = response.bytes().await else {
                continue;
            };
            if bytes.len() > 1024 * 1024 {
                continue;
            }
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            if let Some(outcome) = parse_auth_login_xml(text) {
                return Some(outcome);
            }
        }
        None
    }
}

pub fn extract_nas_sid(headers: &HeaderMap) -> Option<String> {
    for value in headers.get_all(header::COOKIE) {
        let Ok(cookie_header) = value.to_str() else {
            continue;
        };
        for pair in cookie_header.split(';') {
            let Some((name, raw_val)) = pair.trim().split_once('=') else {
                continue;
            };
            if name.trim() == "NAS_SID" {
                let sid = raw_val.trim().trim_matches('"');
                if !sid.is_empty() {
                    return Some(sid.to_string());
                }
            }
        }
    }
    None
}

pub fn is_valid_sid(sid: &str) -> bool {
    !sid.is_empty()
        && sid.len() <= MAX_SID_LEN
        && sid
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

pub fn parse_auth_login_xml(xml: &str) -> Option<QtsAuthOutcome> {
    let auth_passed = extract_xml_tag(xml, "authPassed")?;
    if auth_passed != "1" {
        return Some(QtsAuthOutcome::Unauthenticated);
    }
    let is_admin = extract_xml_tag(xml, "isAdmin").unwrap_or_default();
    if is_admin != "1" {
        return Some(QtsAuthOutcome::NotAdmin);
    }
    let username = extract_xml_tag(xml, "username").unwrap_or_else(|| "admin".to_string());
    Some(QtsAuthOutcome::Admin(username))
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let rest = &xml[start..];
    let end = rest.find(&close)?;
    let raw = rest[..end].trim();
    let unwrapped = raw
        .strip_prefix("<![CDATA[")
        .and_then(|value| value.strip_suffix("]]>"))
        .unwrap_or(raw)
        .trim();
    Some(unwrapped.to_string())
}
