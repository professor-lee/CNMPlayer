use super::{SessionRecord, sync_cookie};
use std::fs;

#[test]
fn failed_save_and_clear_can_be_retried_with_the_same_snapshot() {
    let dir = std::env::temp_dir().join(format!(
        "cnmplayer-session-{}-{}",
        std::process::id(),
        super::now_unix()
    ));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("session.toml");
    fs::create_dir(&path).unwrap();
    let mut saved = Some("old".to_owned());
    let next = Some("new".to_owned());
    assert!(sync_cookie(&mut saved, next.clone(), &path).is_err());
    assert_eq!(saved.as_deref(), Some("old"));
    fs::remove_dir(&path).unwrap();
    sync_cookie(&mut saved, next.clone(), &path).unwrap();
    let stored: SessionRecord = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(stored.cookie, "new");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(sync_cookie(&mut saved, None, &path).is_err());
    assert_eq!(saved, next);
    fs::remove_dir(&path).unwrap();
    sync_cookie(&mut saved, None, &path).unwrap();
    assert_eq!(saved, None);
    fs::remove_dir(dir).unwrap();
}
