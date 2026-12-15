use crate::data::persistence::{PersistenceKey, PersistenceWorker};
use crate::data::{assets, atomic_file};
use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Serialize, Deserialize, Default)]
struct SessionRecord {
    cookie: String,
    updated_at: i64,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct DeviceRecord {
    device_id: String,
}

/// 读取持久化的设备 ID；没有或存档损坏时用 `generate` 生成并写回。
///
/// 设备 ID 与登录态无关，单独存放，登出（删除会话存档）不会让设备身份变化。
/// 写回失败只影响下次启动是否复用，本次仍使用新生成的 ID。
pub fn load_or_create_device_id(generate: impl FnOnce() -> String) -> Result<String> {
    let path = device_path();
    if path.is_file() {
        let raw = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        let record: DeviceRecord = toml::from_str(&raw).unwrap_or_default();
        if is_valid_device_id(&record.device_id) {
            return Ok(record.device_id);
        }
    }

    let device_id = generate();
    let record = DeviceRecord {
        device_id: device_id.clone(),
    };
    let saved = toml::to_string_pretty(&record)
        .context("serialize device id")
        .and_then(|raw| atomic_file::write_atomic_with_mode(&path, raw.as_bytes(), Some(0o600)));
    if let Err(err) = saved {
        log::warn!("设备 ID 保存失败，下次启动将重新生成: {err:#}");
    }
    Ok(device_id)
}

fn is_valid_device_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

pub fn load_cookie() -> Result<Option<String>> {
    let path = session_path();
    if !path.is_file() {
        return Ok(None);
    }

    let raw = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    // 损坏的会话只代表本地登录状态失效：回到登录页，由下一次登录覆盖它。
    // 文件读取权限/IO 错误仍然传播，避免把系统故障伪装成未登录。
    let record: SessionRecord = toml::from_str(&raw).unwrap_or_default();
    let cookie = record.cookie.trim().to_string();
    if cookie.is_empty() {
        return Ok(None);
    }

    Ok(Some(cookie))
}

/// Only the persistence thread accesses the last successful snapshot. Comparing
/// here also handles A → B → A when B is already being written or was coalesced.
pub(crate) struct SessionArchive {
    saved: Arc<Mutex<Option<String>>>,
}

impl SessionArchive {
    pub(crate) fn new(saved: Option<String>) -> Self {
        Self {
            saved: Arc::new(Mutex::new(saved)),
        }
    }

    pub(crate) fn submit(&self, worker: &PersistenceWorker, cookie: Option<String>) {
        let saved = self.saved.clone();
        let _ = worker.enqueue_latest(PersistenceKey::Session, move || {
            sync_cookie(&mut saved.lock(), cookie, &session_path())
        });
    }
}

fn sync_cookie(saved: &mut Option<String>, next: Option<String>, path: &Path) -> Result<()> {
    if let Some(cookie) = next.as_deref() {
        if *saved == next {
            return Ok(());
        }
        save_cookie(path, cookie)?;
    } else {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).with_context(|| format!("remove {}", path.display())),
        }
    }
    *saved = next;
    Ok(())
}

fn save_cookie(path: &Path, cookie: &str) -> Result<()> {
    let record = SessionRecord {
        cookie: cookie.to_string(),
        updated_at: now_unix(),
    };
    let raw = toml::to_string_pretty(&record).context("serialize session cookie")?;
    atomic_file::write_atomic_with_mode(path, raw.as_bytes(), Some(0o600))
}

#[cfg(test)]
mod tests;

fn session_path() -> PathBuf {
    assets::resolve_asset_path(Path::new("auth/session.toml"))
}

fn device_path() -> PathBuf {
    assets::resolve_asset_path(Path::new("auth/device.toml"))
}

pub(super) fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs() as i64)
        .unwrap_or(0)
}
