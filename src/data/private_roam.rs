use crate::data::playback_session::PlaybackSessionTrack;
use crate::data::{assets, atomic_file, session};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// 私人漫游（私人 FM）推荐模式；序列化值即接口的 `mode` 参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PrivateRoamMode {
    #[default]
    Default,
    Familiar,
    Explore,
}

impl PrivateRoamMode {
    /// 接口 `mode` 参数值。
    pub fn api_value(self) -> &'static str {
        match self {
            Self::Default => "DEFAULT",
            Self::Familiar => "FAMILIAR",
            Self::Explore => "EXPLORE",
        }
    }

    /// 轮换顺序：默认 → 熟悉 → 探索 → 默认。
    pub fn next(self) -> Self {
        match self {
            Self::Default => Self::Familiar,
            Self::Familiar => Self::Explore,
            Self::Explore => Self::Default,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PrivateRoamRecord {
    #[serde(default)]
    pub tracks: Vec<PlaybackSessionTrack>,
    pub last_played_index: Option<usize>,
    pub last_played_cover_url: Option<String>,
    pub last_refresh_day: Option<i64>,
    #[serde(default)]
    pub mode: PrivateRoamMode,
    pub updated_at: i64,
}

pub fn load() -> Result<Option<PrivateRoamRecord>> {
    let path = session_path();
    if !path.is_file() {
        return Ok(None);
    }

    let raw = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let record: PrivateRoamRecord =
        toml::from_str(&raw).with_context(|| format!("parse {}", path.display()))?;
    if record.tracks.is_empty() && record.last_played_cover_url.is_none() {
        return Ok(None);
    }

    Ok(Some(record))
}

pub fn save(mut record: PrivateRoamRecord) -> Result<()> {
    let path = session_path();
    record.updated_at = session::now_unix();
    let raw = toml::to_string_pretty(&record).context("serialize private roam session")?;
    atomic_file::write_atomic(&path, raw.as_bytes())
}

pub fn clear() -> Result<()> {
    let path = session_path();
    if path.is_file() {
        fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
    }
    Ok(())
}

fn session_path() -> PathBuf {
    assets::resolve_asset_path(Path::new("private_roam/session.toml"))
}
