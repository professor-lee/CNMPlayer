use super::{MprisName, metadata_update, resolve_mpris_name};
use crate::app::mpris_bridge::MetadataUpdate;
use crate::app::playback_controller::PlaybackTrack;

#[test]
fn logout_clears_metadata_once_and_replaying_the_same_song_exports_it_again() {
    let mut last = None;
    let mut track = PlaybackTrack {
        song_id: "42".into(),
        title: "第一首".into(),
        artist: "歌手".into(),
        album: "专辑".into(),
        duration_ms: 120_000,
        cover_url: None,
        cover: None,
        lyrics: None,
    };
    assert!(matches!(
        metadata_update(&mut last, Some(&track)),
        MetadataUpdate::Set(ref exported) if exported.title == "第一首"
    ));
    assert!(matches!(
        metadata_update(&mut last, Some(&track)),
        MetadataUpdate::Unchanged
    ));
    track.title = "修正后的标题".into();
    assert!(matches!(
        metadata_update(&mut last, Some(&track)),
        MetadataUpdate::Set(ref exported) if exported.title == "修正后的标题"
    ));
    assert!(matches!(
        metadata_update(&mut last, None),
        MetadataUpdate::Clear
    ));
    assert!(last.is_none());
    assert!(matches!(
        metadata_update(&mut last, None),
        MetadataUpdate::Unchanged
    ));
    assert!(matches!(
        metadata_update(&mut last, Some(&track)),
        MetadataUpdate::Set(ref exported) if exported.song_id == "42"
    ));
}

#[test]
fn mpris_name_templates_preserve_text_and_replace_only_the_supported_token() {
    for (template, title, expected) in [
        ("", None, "CNMPlayer"),
        (" \t ", Some("歌曲"), "CNMPlayer"),
        ("我的播放器", Some("歌曲"), "我的播放器"),
        ("CNMPlayer · @play", Some("晴天"), "CNMPlayer · 晴天"),
        ("@play / @play", Some("歌名"), "歌名 / 歌名"),
        ("@pause @play", Some("@play"), "@pause @play"),
        (" @play ", None, " CNMPlayer "),
        ("@play", Some("   "), "CNMPlayer"),
    ] {
        assert_eq!(resolve_mpris_name(template, title), expected);
    }
}

#[test]
fn mpris_name_follows_track_and_configuration_changes_without_duplicate_updates() {
    let mut name = MprisName::new("正在播放：@play", None);
    assert_eq!(&*name.identity, "正在播放：CNMPlayer");
    assert!(name.update("正在播放：@play", Some("第一首")));
    assert_eq!(&*name.identity, "正在播放：第一首");
    assert!(!name.update("正在播放：@play", Some("第一首")));
    assert!(name.update("正在播放：@play", Some("第二首")));
    assert_eq!(&*name.identity, "正在播放：第二首");
    assert!(name.update("我的播放器", Some("第二首")));
    assert_eq!(&*name.identity, "我的播放器");
    assert!(!name.update("我的播放器", Some("第三首")));
    assert!(name.update("", Some("第三首")));
    assert_eq!(&*name.identity, "CNMPlayer");
    assert!(!name.update("CNMPlayer", None));
    assert!(name.update("@play", Some("第四首")));
    assert!(name.update("@play", None));
    assert_eq!(&*name.identity, "CNMPlayer");
}
