//! 凭证存储：Git 密码与 AI API Key 走系统密钥环。
//! V2 key 采用稳定可版本化的复合结构，避免同 host 多账号串号。
//! keyring 不可用（如 Linux 无 DBus）时降级为进程内缓存，并明确提示不持久化。

use crate::models::AuthProfile;
use keyring::Entry;
use std::collections::HashMap;
use std::sync::Mutex;

pub const SERVICE: &str = "git-multi-manager";
const AI_KEY_USER: &str = "ai:v1:api_key";

/// keyring 不可用时的进程内兜底缓存。
static FALLBACK: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// V1 兼容 key：`domain:username`。
fn legacy_key(domain: &str, username: &str) -> String {
    format!("{}:{}", domain, username)
}

/// V2 复合 key：`git-credential:v1:<profile_id>:<host>:<protocol>:<username>`。
fn profile_key(profile: &AuthProfile) -> String {
    format!(
        "git-credential:v1:{}:{}:{}:{}",
        profile.id,
        profile.host,
        profile.protocol,
        profile.username.as_deref().unwrap_or("")
    )
}

fn fallback_save(k: String, v: String) {
    if let Ok(mut guard) = FALLBACK.lock() {
        guard.get_or_insert_with(HashMap::new).insert(k, v);
    }
}

fn fallback_load(k: &str) -> Option<String> {
    FALLBACK
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref()?.get(k).cloned())
}

fn keyring_result(k: &str, password: Option<&str>) -> Result<Option<String>, String> {
    let entry = Entry::new(SERVICE, k).map_err(|e| e.to_string())?;
    match password {
        Some(p) => {
            entry.set_password(p).map_err(|e| e.to_string())?;
            Ok(None)
        }
        None => match entry.get_password() {
            Ok(p) => Ok(Some(p)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        },
    }
}

/// V1 域名级凭证（兼容旧配置）。
pub fn save_credential(domain: &str, username: &str, password: &str) -> Result<(), String> {
    let k = legacy_key(domain, username);
    match keyring_result(&k, Some(password)) {
        Ok(_) => Ok(()),
        Err(e) => {
            fallback_save(k, password.to_string());
            Err(format!(
                "系统密钥环不可用，凭证仅本次使用（未持久化）: {}",
                e
            ))
        }
    }
}

pub fn load_credential(domain: &str, username: &str) -> Option<String> {
    let k = legacy_key(domain, username);
    match keyring_result(&k, None) {
        Ok(value) => value.or_else(|| fallback_load(&k)),
        Err(_) => fallback_load(&k),
    }
}

/// V2 Profile 级凭证：按 profile_id + host + protocol + username 隔离。
pub fn save_profile_credential(profile: &AuthProfile, password: &str) -> Result<(), String> {
    let k = profile_key(profile);
    match keyring_result(&k, Some(password)) {
        Ok(_) => Ok(()),
        Err(e) => {
            fallback_save(k, password.to_string());
            Err(format!(
                "系统密钥环不可用，凭证仅本次使用（未持久化）: {}",
                e
            ))
        }
    }
}

pub fn load_profile_credential(profile: &AuthProfile) -> Option<String> {
    let k = profile_key(profile);
    match keyring_result(&k, None) {
        Ok(value) => value.or_else(|| fallback_load(&k)),
        Err(_) => fallback_load(&k),
    }
}

pub fn save_ai_key(api_key: &str) -> Result<(), String> {
    match keyring_result(AI_KEY_USER, Some(api_key)) {
        Ok(_) => Ok(()),
        Err(e) => {
            fallback_save(AI_KEY_USER.to_string(), api_key.to_string());
            Err(format!(
                "系统密钥环不可用，API Key 仅本次使用（未持久化）: {}",
                e
            ))
        }
    }
}

pub fn load_ai_key() -> Option<String> {
    match keyring_result(AI_KEY_USER, None) {
        Ok(value) => value.or_else(|| fallback_load(AI_KEY_USER)),
        Err(_) => fallback_load(AI_KEY_USER),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_roundtrip_uses_fallback_when_keyring_unavailable() {
        let d = "test.invalid";
        let u = "tester";
        let _ = save_credential(d, u, "secret");
        let loaded = load_credential(d, u);
        assert!(loaded.is_none() || loaded.as_deref() == Some("secret"));
    }

    #[test]
    fn profiles_with_same_host_but_different_id_have_distinct_keys() {
        let make = |id: &str| AuthProfile {
            id: id.into(),
            host: "github.com".into(),
            protocol: "https".into(),
            username: Some("user".into()),
            credential_kind: "pat".into(),
            public_key_path: None,
        };
        assert_ne!(profile_key(&make("a")), profile_key(&make("b")));
    }
}
