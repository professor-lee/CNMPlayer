use super::{AudioQuality, Config, DownloadQuality, GraphicsProtocol, VisualizeMode};
use serde::Deserialize;

#[test]
fn missing_download_quality_follows_playback_without_rewriting_preferences() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("default.toml");
    std::fs::write(&path, "audio_quality = 'hires'\n").unwrap();
    let mut config = Config::load_from_path(&path).unwrap();
    assert_eq!(config.playback_quality(false), AudioQuality::Exhigh);
    assert_eq!(config.download_quality(false), AudioQuality::Exhigh);
    assert_eq!(config.download_quality(true), AudioQuality::Hires);
    let saved: Config = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(saved.audio_quality, AudioQuality::Hires);
    assert_eq!(saved.download_audio_quality, DownloadQuality::Follow);
    config.audio_quality = AudioQuality::Higher;
    assert_eq!(config.download_quality(false), AudioQuality::Higher);
}

#[test]
fn fixed_download_levels_survive_upgrade_and_cycle_without_entering_playback() {
    use DownloadQuality::{Fixed, Follow};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("default.toml");
    for level in AudioQuality::ALL_LEVELS {
        let raw = level.as_api_level();
        std::fs::write(
            &path,
            format!("audio_quality = 'higher'\ndownload_audio_quality = '{raw}'\n"),
        )
        .unwrap();
        let config = Config::load_from_path(&path).unwrap();
        assert_eq!(config.download_quality(true), level);
        assert_eq!(config.download_quality(false), level.clamp_for_vip(false));
        assert_eq!(
            Config::load_from_path(&path)
                .unwrap()
                .download_audio_quality,
            Fixed(level)
        );
    }
    for (vip, last) in [
        (false, AudioQuality::Exhigh),
        (true, AudioQuality::Jymaster),
    ] {
        assert_eq!(Follow.cycle(-1, vip), Fixed(last));
        assert_eq!(Fixed(last).cycle(1, vip), Follow);
        assert_eq!(Follow.cycle(1, vip), Fixed(AudioQuality::Standard));
        assert_eq!(Fixed(AudioQuality::Standard).cycle(-1, vip), Follow);
        assert_eq!(last.cycle(1, vip), AudioQuality::Standard);
    }
    std::fs::write(&path, "audio_quality = 'follow'\n").unwrap();
    assert!(Config::load_from_path(&path).is_err());
}

#[derive(Debug, Deserialize)]
struct GraphicsProtocolWrapper {
    protocol: GraphicsProtocol,
}

#[test]
fn graphics_protocol_keeps_legacy_values_loadable() {
    let cases = [
        ("off", GraphicsProtocol::Off),
        ("halfblocks", GraphicsProtocol::Halfblocks),
        ("auto", GraphicsProtocol::Halfblocks),
        ("sixel", GraphicsProtocol::Sixel),
        ("kitty", GraphicsProtocol::Kitty),
        ("iterm2", GraphicsProtocol::Iterm2),
    ];

    for (raw, expected) in cases {
        let parsed: GraphicsProtocolWrapper =
            toml::from_str(&format!("protocol = \"{}\"", raw)).unwrap();
        assert_eq!(parsed.protocol, expected);
    }
}

#[test]
fn protocol_fallback_does_not_change_the_saved_choice() {
    use GraphicsProtocol::*;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("default.toml");
    let original = Config {
        graphics_protocol: Kitty,
        ..Config::default()
    };
    original.save_to_path(&path).unwrap();
    let before = std::fs::read(&path).unwrap();
    let mut cfg = Config::load_from_path(&path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(cfg.cover_protocol(), Halfblocks);
    cfg.terminal.sixel = true;
    cfg.show_hints = !cfg.show_hints;
    cfg.save_to_path(&path).unwrap();
    let mut reloaded = Config::load_from_path(&path).unwrap();
    assert!(!reloaded.terminal.sixel);
    reloaded.terminal.kitty = true;
    assert_eq!(reloaded.cover_protocol(), Kitty);
    cfg.cycle_graphics(1);
    assert_eq!(cfg.cover_protocol(), Sixel);
    cfg.save_to_path(&path).unwrap();
    assert_eq!(
        Config::load_from_path(&path).unwrap().graphics_protocol,
        Sixel
    );
    cfg.cycle_graphics(1);
    assert_eq!(cfg.cover_protocol(), Off);
    cfg.cycle_graphics(-1);
    assert_eq!(cfg.cover_protocol(), Sixel);
}

#[test]
fn protocol_menu_follows_session_capabilities_and_starts_plain_tty_in_ascii() {
    use GraphicsProtocol::*;
    let mut cfg = Config::default();
    cfg.terminal.tty = true;
    assert_eq!(cfg.cover_protocol(), Off);
    cfg.cycle_graphics(1);
    assert_eq!(cfg.cover_protocol(), Halfblocks);
    cfg.cycle_graphics(1);
    assert_eq!(cfg.cover_protocol(), Off);
    cfg.terminal.tty = false;
    cfg.terminal.kitty = true;
    cfg.terminal.iterm2 = true;
    cfg.terminal.sixel = true;
    for p in [Halfblocks, Kitty, Iterm2, Sixel, Off] {
        cfg.cycle_graphics(1);
        assert_eq!(cfg.cover_protocol(), p);
    }
}

/// 「仅歌词」曾经写作 `off`；手改或沿用旧配置的用户不能因为改名而丢档位。
#[test]
fn visualize_keeps_legacy_off_value_loadable() {
    #[derive(Debug, Deserialize)]
    struct VisualizeWrapper {
        visualize: VisualizeMode,
    }

    let cases = [
        ("lyrics", VisualizeMode::Lyrics),
        ("off", VisualizeMode::Lyrics),
        ("hidden", VisualizeMode::Hidden),
        ("bars", VisualizeMode::Bars),
        ("oscilloscope", VisualizeMode::Oscilloscope),
        ("vector", VisualizeMode::Vector),
    ];

    for (raw, expected) in cases {
        let parsed: VisualizeWrapper = toml::from_str(&format!("visualize = \"{}\"", raw)).unwrap();
        assert_eq!(parsed.visualize, expected);
    }
}

#[test]
fn visualize_cycles_all_modes_without_external_dependencies() {
    let modes = [
        VisualizeMode::Hidden,
        VisualizeMode::Lyrics,
        VisualizeMode::Bars,
        VisualizeMode::Oscilloscope,
        VisualizeMode::Vector,
    ];
    for (index, mode) in modes.iter().copied().enumerate() {
        assert_eq!(mode.cycle(1), modes[(index + 1) % modes.len()]);
        assert_eq!(
            mode.cycle(-1),
            modes[(index + modes.len() - 1) % modes.len()]
        );
        assert_eq!(mode.cycle(0), mode);
    }
}

#[test]
fn fps_loading_rejects_zero_and_preserves_every_positive_u32() {
    let dir =
        std::env::temp_dir().join(format!("cnmplayer-fps-config-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("default.toml");
    for fps in [0, 2, 144, u32::MAX] {
        let cfg = super::Config {
            ui_fps: fps,
            ..super::Config::default()
        };
        let raw = toml::to_string_pretty(&cfg).unwrap();
        std::fs::write(&path, &raw).unwrap();
        let loaded = super::Config::load_from_path(&path);
        if fps == 0 {
            assert!(loaded.unwrap_err().to_string().contains("ui_fps"));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        } else {
            assert_eq!(loaded.unwrap().ui_fps, fps);
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn partial_user_configuration_preserves_overrides_and_completes_nested_fields() {
    let dir = std::env::temp_dir().join(format!(
        "cnmplayer-partial-config-test-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("default.toml");
    std::fs::write(
        &path,
        "ui_fps = 144\ntransparent_background = true\nmpris_name = '播放器 · @play'\n[cache]\nmax_age_days = 11\n",
    )
    .unwrap();
    let loaded = super::Config::load_from_path(&path).unwrap();
    assert_eq!(loaded.ui_fps, 144);
    assert!(loaded.transparent_background);
    assert_eq!(loaded.cache.max_age_days, 11);
    assert_eq!(loaded.mpris_name, "播放器 · @play");
    let saved = std::fs::read_to_string(&path).unwrap();
    let reparsed: super::Config = toml::from_str(&saved).unwrap();
    assert_eq!(reparsed.ui_fps, 144);
    assert_eq!(reparsed.cache.max_age_days, 11);
    assert_eq!(reparsed.mpris_name, "播放器 · @play");
    assert_eq!(
        toml::to_string(&loaded).unwrap(),
        toml::to_string(&reparsed).unwrap()
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn lyric_frame_divisor_is_clamped_to_supported_range() {
    let dir = std::env::temp_dir().join(format!(
        "cnmplayer-lyric-divisor-test-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("default.toml");
    for (raw, expected) in [
        ("lyric_frame_divisor = 0\n", 1),
        ("lyric_frame_divisor = 99\n", 8),
    ] {
        std::fs::write(&path, raw).unwrap();
        let loaded = super::Config::load_from_path(&path).unwrap();
        assert_eq!(loaded.lyric_frame_divisor, expected);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn invalid_user_values_are_rejected_without_defaulting_or_rewriting() {
    let dir = std::env::temp_dir().join(format!(
        "cnmplayer-invalid-values-test-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("default.toml");
    for raw in [
        "ui_fps = 'fast'\n",
        "download_path = 'relative/downloads'\n",
        "download_path = '  ../downloads  '\n",
        "download_path = false\n",
        "cache = false\n",
        "[cache]\nmax_age_days = -1\n",
    ] {
        std::fs::write(&path, raw).unwrap();
        assert!(super::Config::load_from_path(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn download_path_distinguishes_missing_disabled_and_absolute_across_save() {
    let dir = std::env::temp_dir().join(format!(
        "cnmplayer-download-config-test-{}",
        std::process::id(),
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("default.toml");
    std::fs::write(&path, "ui_fps = 42\n").unwrap();
    let missing = super::Config::load_from_path(&path).unwrap();
    assert_eq!(missing.download_path, None);
    assert_eq!(
        super::Config::load_from_path(&path).unwrap().download_path,
        None
    );
    for value in ["", "   ", "Null", "  nUlL  "] {
        std::fs::write(&path, format!("download_path = '{value}'\n")).unwrap();
        let disabled = super::Config::load_from_path(&path).unwrap();
        assert_eq!(disabled.download_path.as_deref(), Some("Null"));
        disabled.save_to_path(&path).unwrap();
        assert_eq!(
            super::Config::load_from_path(&path)
                .unwrap()
                .download_path
                .as_deref(),
            Some("Null")
        );
    }
    let absolute = dir.join("not-created-by-loading");
    let cfg = super::Config {
        download_path: Some(format!("  {}  ", absolute.display())),
        ..super::Config::default()
    };
    cfg.save_to_path(&path).unwrap();
    let loaded = super::Config::load_from_path(&path).unwrap();
    assert_eq!(loaded.download_path.as_deref(), absolute.to_str());
    assert!(!absolute.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn corrupt_config_is_rejected_without_replacement() {
    let dir = std::env::temp_dir().join(format!("cnmplayer-config-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("default.toml");
    std::fs::write(&path, "not = [valid").unwrap();
    assert!(super::Config::load_from_path(&path).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "not = [valid");
    let _ = std::fs::remove_dir_all(dir);
}
