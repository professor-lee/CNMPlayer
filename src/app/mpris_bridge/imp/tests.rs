use super::{MprisBridge, file_url};
use crate::app::mpris_bridge::{MetadataUpdate, MprisSyncPayload, PendingSnapshot};
use crate::app::playback_controller::PlaybackRuntimeState;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

#[test]
fn artwork_uri_escapes_path_bytes_without_losing_non_utf8_names() {
    let path = Path::new(OsStr::from_bytes(b"/tmp/a b#?%/\xe6\xad\x8c\xff.img"));
    assert_eq!(
        file_url(path).as_deref(),
        Some("file:///tmp/a%20b%23%3F%25/%E6%AD%8C%FF.img")
    );
    let relative = Path::new("cache #1/art-_.~.img");
    let url = file_url(relative).unwrap();
    assert!(url.starts_with("file:///"));
    assert!(url.ends_with("/cache%20%231/art-_.~.img"));
}

#[test]
fn linux_watch_keeps_clear_until_consumed_and_rearms_after_take() {
    let (tx, mut rx) = see::unsync::channel(());
    let (_events, event_rx) = mpsc::channel();
    let inbox = PendingSnapshot::default();
    let bridge = MprisBridge {
        tx,
        pending: inbox.clone(),
        event_rx,
    };
    let payload = |metadata| MprisSyncPayload {
        identity: Arc::new("CNMPlayer".into()),
        playback: PlaybackRuntimeState::Stopped,
        position: Duration::ZERO,
        metadata,
    };
    bridge.update(payload(MetadataUpdate::Clear));
    bridge.update(payload(MetadataUpdate::Unchanged));
    assert!(rx.has_changed().unwrap());
    rx.mark_unchanged();
    assert!(matches!(
        inbox.take().unwrap().metadata,
        MetadataUpdate::Clear
    ));
    assert!(!rx.has_changed().unwrap());
    bridge.update(payload(MetadataUpdate::Unchanged));
    assert!(rx.has_changed().unwrap());
    assert!(matches!(
        inbox.take().unwrap().metadata,
        MetadataUpdate::Unchanged
    ));
}
