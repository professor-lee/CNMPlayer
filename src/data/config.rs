use crate::data::{assets, atomic_file};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::LazyLock;
const LEGACY_STARTUP_FOLDER_KEY: &str = concat!("default", "_opening", "_folder");
const LEGACY_STARTUP_FOLDER_KEY_KEBAB: &str = concat!("default", "-opening", "-folder");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GraphicsProtocol {
    Off,
    #[serde(alias = "auto")]
    Halfblocks,
    Kitty,
    Iterm2,
    Sixel,
}

impl Default for GraphicsProtocol {
    fn default() -> Self {
        DEFAULT_CONFIG.config.graphics_protocol
    }
}

impl GraphicsProtocol {
    const ALL: [Self; 5] = [
        Self::Off,
        Self::Halfblocks,
        Self::Kitty,
        Self::Iterm2,
        Self::Sixel,
    ];

    fn supported(self, caps: crate::terminal::graphics::Capabilities) -> bool {
        match self {
            Self::Off | Self::Halfblocks => true,
            Self::Kitty => caps.kitty,
            Self::Iterm2 => caps.iterm2,
            Self::Sixel => caps.sixel,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Halfblocks => "Halfblocks",
            Self::Kitty => "Kitty",
            Self::Iterm2 => "iTerm2",
            Self::Sixel => "Sixel",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub theme: String,
    pub ui_fps: u32,
    pub visualize: VisualizeMode,
    pub eq_bands_db: [f32; crate::tmplayer::app::state::EQ_BANDS],
    pub transparent_background: bool,
    pub album_border: bool,
    pub graphics_protocol: GraphicsProtocol,
    // Session-only, including in fullscreen's Config clone. Never persist a fallback.
    #[serde(skip)]
    pub(crate) terminal: crate::terminal::graphics::Capabilities,
    #[serde(skip)]
    pub(crate) tty_halfblocks: bool,
    pub bars_gap: bool,
    pub bar_number: BarNumber,
    pub bar_channels: BarChannels,
    pub bar_channel_reverse: bool,
    pub default_opening_title: String,
    pub language: Language,
    pub page_lyrics: bool,
    /// 歌词浮窗是否允许鼠标拖动。
    pub page_lyrics_drag: bool,
    /// 拖动结束后是否吸附到最近的边。
    pub page_lyrics_snap: bool,
    /// 歌词浮窗左上角在内容区内的归一化位置（0..=1）。
    pub page_lyrics_pos_x: f32,
    pub page_lyrics_pos_y: f32,
    /// 有 YRC 数据时使用逐字着色。仅影响显示；歌词读取始终包含 YRC。
    pub word_lyrics: bool,
    /// 有翻译时显示翻译行。仅影响显示；歌词读取始终包含翻译。
    pub lyric_translation: bool,
    /// 歌词刷新间隔 = 全局帧间隔 × 该倍率（1 = 跟随 `ui_fps`）。
    pub lyric_frame_divisor: u32,
    pub audio_quality: AudioQuality,
    pub download_audio_quality: DownloadQuality,
    /// 缺省使用系统音乐目录；显式空串或 Null 禁用，其他值必须是绝对路径。
    pub download_path: Option<String>,
    pub playback_memory: bool,
    pub show_hints: bool,
    pub small_window_display: bool,
    pub home_more_recommend: bool,
    /// 听歌上报：切歌或停止时把收听时长报给网易云“听歌排行”。
    pub scrobble: bool,
    /// MPRIS Identity 模板；留空使用 CNMPlayer，`@play` 替换为当前曲名。
    pub mpris_name: String,
    pub cache: CacheConfig,
    pub keybind_search_box: String,
    pub keybind_fullscreen: String,
    pub keybind_settings: String,
    pub keybind_sidebar: String,
    pub keybind_quit: String,
    pub keybind_page_up: String,
    pub keybind_page_down: String,
    pub keybind_prev: String,
    pub keybind_next: String,
    pub keybind_toggle_play_pause: String,
    pub keybind_toggle_mode: String,
    pub keybind_fullscreen_prev: String,
    pub keybind_fullscreen_next: String,
    pub keybind_fullscreen_toggle_play_pause: String,
    pub keybind_fullscreen_toggle_mode: String,
    pub keybind_fullscreen_eq: String,
    pub keybind_fullscreen_eq_reset: String,
    pub keybind_toggle_like_fullscreen: String,
    pub keybind_toggle_like_collapsed: String,
    pub keybind_small_window_toggle: String,
    /// 主应用：下载当前聚焦的单曲。
    pub keybind_download: String,
    /// 全屏页：下载当前播放的单曲。
    pub keybind_download_fullscreen: String,
    /// 主应用：收藏 / 取消收藏当前歌手页的歌手或歌单页的歌单、专辑、EP、Single。
    pub keybind_toggle_subscribe: String,
    /// 全屏页：进入当前歌曲的歌手页（多歌手时连按轮询，停按后进入）。
    pub keybind_fullscreen_open_artist: String,
    /// 全屏页：进入当前歌曲的专辑页。
    pub keybind_fullscreen_open_album: String,
    /// 主应用：私人漫游页轮换推荐模式（默认 / 熟悉 / 探索）并重新拉取列表。
    pub keybind_private_roam_mode: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheCleanStrategy {
    Size,
    Age,
    Both,
}

impl Default for CacheCleanStrategy {
    fn default() -> Self {
        DEFAULT_CONFIG.config.cache.clean_strategy
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheConfig {
    pub path: Option<String>,
    pub clean_strategy: CacheCleanStrategy,
    pub max_size_mb: u64,
    pub max_age_days: u64,
    pub clean_on_startup: bool,
}

impl Default for CacheConfig {
    fn default() -> Self {
        DEFAULT_CONFIG.config.cache.clone()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VisualizeMode {
    /// 只显示歌词，不画可视化。旧配置里写的就是 `off`，故保留该别名。
    #[serde(alias = "off")]
    Lyrics,
    /// 右侧（可视化 + 歌词）整块收起，全屏页只留歌曲信息区，并摊满整宽。
    Hidden,
    Bars,
    Oscilloscope,
    /// 左右声道作 X/Y 的李萨如图（矢量模式），直接读播放链路上的 PCM 抽头。
    Vector,
}

impl VisualizeMode {
    /// 按「显示内容由少到多」在所有五档之间循环。
    pub fn cycle(self, delta: i32) -> Self {
        const MODES: [VisualizeMode; 5] = [
            VisualizeMode::Hidden,
            VisualizeMode::Lyrics,
            VisualizeMode::Bars,
            VisualizeMode::Oscilloscope,
            VisualizeMode::Vector,
        ];

        let index = MODES.iter().position(|mode| *mode == self).unwrap_or(1) as i32;
        MODES[((index as i64 + delta as i64).rem_euclid(MODES.len() as i64)) as usize]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BarChannels {
    Stereo,
    Mono,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BarNumber {
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "16")]
    N16,
    #[serde(rename = "32")]
    N32,
    #[serde(rename = "48")]
    N48,
    #[serde(rename = "64")]
    N64,
    #[serde(rename = "80")]
    N80,
    #[serde(rename = "96")]
    N96,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Zh,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioQuality {
    #[serde(rename = "standard")]
    Standard,
    #[serde(rename = "higher")]
    Higher,
    #[serde(rename = "exhigh")]
    Exhigh,
    #[serde(rename = "lossless")]
    Lossless,
    #[serde(rename = "hires")]
    Hires,
    #[serde(rename = "jyeffect")]
    Jyeffect,
    #[serde(rename = "sky")]
    Sky,
    #[serde(rename = "dolby")]
    Dolby,
    #[serde(rename = "jymaster")]
    Jymaster,
}

impl AudioQuality {
    const ALL_LEVELS: [Self; 9] = [
        Self::Standard,
        Self::Higher,
        Self::Exhigh,
        Self::Lossless,
        Self::Hires,
        Self::Jyeffect,
        Self::Sky,
        Self::Dolby,
        Self::Jymaster,
    ];

    pub fn as_api_level(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Higher => "higher",
            Self::Exhigh => "exhigh",
            Self::Lossless => "lossless",
            Self::Hires => "hires",
            Self::Jyeffect => "jyeffect",
            Self::Sky => "sky",
            Self::Dolby => "dolby",
            Self::Jymaster => "jymaster",
        }
    }

    pub fn clamp_for_vip(self, vip_unlocked: bool) -> Self {
        if vip_unlocked {
            self
        } else {
            match self {
                Self::Standard | Self::Higher | Self::Exhigh => self,
                _ => Self::Exhigh,
            }
        }
    }

    fn levels(vip_unlocked: bool) -> &'static [Self] {
        if vip_unlocked {
            &Self::ALL_LEVELS
        } else {
            &Self::ALL_LEVELS[..=Self::Exhigh as usize]
        }
    }

    pub fn cycle(self, delta: i32, vip_unlocked: bool) -> Self {
        let options = Self::levels(vip_unlocked);
        let current = self.clamp_for_vip(vip_unlocked) as i32;
        options[(current + delta).rem_euclid(options.len() as i32) as usize]
    }
}

/// `follow` 仅是下载偏好，不是可发送给音频 API 的档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadQuality {
    #[serde(rename = "follow")]
    Follow,
    #[serde(untagged)]
    Fixed(AudioQuality),
}

impl DownloadQuality {
    pub(crate) fn cycle(self, delta: i32, vip_unlocked: bool) -> Self {
        let levels = AudioQuality::levels(vip_unlocked);
        let current = match self {
            Self::Follow => 0,
            Self::Fixed(level) => level.clamp_for_vip(vip_unlocked) as i32 + 1,
        };
        match (current + delta).rem_euclid(levels.len() as i32 + 1) {
            0 => Self::Follow,
            next => Self::Fixed(levels[next as usize - 1]),
        }
    }
}

/// 只解析已经提供的值。缺少该键与显式禁用的含义不同。
pub(crate) fn configured_download_directory(raw: &str) -> Option<&std::path::Path> {
    let value = raw.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("Null") {
        None
    } else {
        Some(std::path::Path::new(value))
    }
}

fn is_legacy_sidebar_default(value: &str) -> bool {
    let normalized = value.trim().to_ascii_lowercase().replace(' ', "");
    normalized == "alt+b"
}

struct DefaultConfig {
    config: Config,
    table: toml::Table,
}

static DEFAULT_CONFIG: LazyLock<DefaultConfig> = LazyLock::new(|| {
    let table: toml::Table = toml::from_str(assets::default_config_toml())
        .expect("invalid embedded config/default.toml: malformed TOML");
    // Config and CacheConfig have no serde defaults: an incomplete template is
    // a development error, never a recursive request for Config::default().
    let config: Config = toml::Value::Table(table.clone())
        .try_into()
        .expect("invalid embedded config/default.toml: incomplete or invalid configuration");
    assert!(
        config.ui_fps != 0,
        "invalid embedded config/default.toml: ui_fps must be greater than zero"
    );
    DefaultConfig { config, table }
});

impl Default for Config {
    fn default() -> Self {
        DEFAULT_CONFIG.config.clone()
    }
}

/// Fill only absent keys, recursively; explicit values (including false, empty
/// strings and invalid types) always win and are validated by deserialization.
fn complete_missing_fields(user: &mut toml::Table, defaults: &toml::Table) -> bool {
    let mut changed = false;
    for (key, default) in defaults {
        match user.get_mut(key) {
            None => {
                user.insert(key.clone(), default.clone());
                changed = true;
            }
            Some(toml::Value::Table(table)) => {
                if let toml::Value::Table(default_table) = default {
                    changed |= complete_missing_fields(table, default_table);
                }
            }
            Some(_) => {}
        }
    }
    changed
}

impl Config {
    pub(crate) fn cover_protocol(&self) -> GraphicsProtocol {
        if self.terminal.tty && !self.tty_halfblocks {
            GraphicsProtocol::Off
        } else if self.graphics_protocol.supported(self.terminal) {
            self.graphics_protocol
        } else {
            GraphicsProtocol::Halfblocks
        }
    }

    pub(crate) fn cycle_graphics(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let current = self.cover_protocol();
        let mut choices = GraphicsProtocol::ALL
            .into_iter()
            .filter(|p| p.supported(self.terminal));
        let count = choices.clone().count() as i32;
        let index = choices.clone().position(|p| p == current).unwrap() as i32;
        let next = (index + delta.rem_euclid(count)) % count;
        self.graphics_protocol = choices.nth(next as usize).unwrap();
        self.tty_halfblocks =
            self.terminal.tty && self.graphics_protocol == GraphicsProtocol::Halfblocks;
    }
    /// 权限属于本次会话，不能用临时降档覆盖用户偏好。
    pub(crate) fn playback_quality(&self, vip_unlocked: bool) -> AudioQuality {
        self.audio_quality.clamp_for_vip(vip_unlocked)
    }

    pub(crate) fn download_quality(&self, vip_unlocked: bool) -> AudioQuality {
        match self.download_audio_quality {
            DownloadQuality::Follow => self.playback_quality(vip_unlocked),
            DownloadQuality::Fixed(level) => level.clamp_for_vip(vip_unlocked),
        }
    }

    pub fn load_or_default() -> Result<Self> {
        LazyLock::force(&DEFAULT_CONFIG);
        assets::ensure_assets_ready()?;
        Self::load_from_path(&Self::default_path())
    }

    fn load_from_path(path: &std::path::Path) -> Result<Self> {
        if !path.exists() {
            let cfg = Self::default();
            atomic_file::write_atomic(path, assets::default_config_toml().as_bytes())?;
            return Ok(cfg);
        }

        let raw = fs::read_to_string(path)?;
        let mut user: toml::Table =
            toml::from_str(&raw).with_context(|| format!("parse {}", path.display()))?;
        let legacy_startup_folder_key_present = user.contains_key(LEGACY_STARTUP_FOLDER_KEY_KEBAB)
            || user.contains_key(LEGACY_STARTUP_FOLDER_KEY);
        let completed = complete_missing_fields(&mut user, &DEFAULT_CONFIG.table);
        let mut cfg: Config = toml::Value::Table(user)
            .try_into()
            .with_context(|| format!("parse {}", path.display()))?;
        if let Some(raw) = &mut cfg.download_path {
            match configured_download_directory(raw) {
                None => *raw = "Null".to_owned(),
                Some(dir) if !dir.is_absolute() => {
                    let reason = match cfg.language {
                        Language::Zh => "download_path 必须是绝对路径、空字符串或 Null",
                        Language::En => {
                            "download_path must be an absolute path, an empty string, or Null"
                        }
                    };
                    anyhow::bail!("{reason}: {}", path.display());
                }
                Some(_) => {
                    if raw.len() != raw.trim().len() {
                        *raw = raw.trim().to_owned();
                    }
                }
            }
        }

        anyhow::ensure!(
            cfg.ui_fps != 0,
            "invalid ui_fps in {}: must be greater than zero",
            path.display()
        );

        cfg.page_lyrics_pos_x = cfg.page_lyrics_pos_x.clamp(0.0, 1.0);
        cfg.page_lyrics_pos_y = cfg.page_lyrics_pos_y.clamp(0.0, 1.0);
        cfg.lyric_frame_divisor = cfg.lyric_frame_divisor.clamp(1, 8);

        let mut migrated_legacy_sidebar = false;
        if is_legacy_sidebar_default(&cfg.keybind_sidebar) {
            cfg.keybind_sidebar
                .clone_from(&DEFAULT_CONFIG.config.keybind_sidebar);
            migrated_legacy_sidebar = true;
        }

        if completed || legacy_startup_folder_key_present || migrated_legacy_sidebar {
            cfg.save_to_path(path)?;
        }

        Ok(cfg)
    }

    pub fn save(&self) -> Result<()> {
        assets::ensure_assets_ready()?;
        self.save_to_path(&Self::default_path())
    }

    fn save_to_path(&self, path: &std::path::Path) -> Result<()> {
        let raw = toml::to_string_pretty(self).context("serialize configuration")?;
        atomic_file::write_atomic(path, raw.as_bytes())
    }

    fn default_path() -> PathBuf {
        assets::resolve_config_path()
    }
}

#[cfg(test)]
mod tests;
