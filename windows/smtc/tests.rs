use super::commit_metadata;
use windows::core::{Error, HRESULT};

#[test]
fn failed_set_thumbnail_still_commits_text() {
    let mut committed = false;
    commit_metadata(
        Some(Ok(42_u8)),
        |reference| {
            assert_eq!(*reference, 42);
            Err(Error::from_hresult(HRESULT(-1)))
        },
        || {
            committed = true;
            Ok(())
        },
    )
    .unwrap();
    assert!(committed);
}

#[test]
fn failed_artwork_creation_does_not_hide_commit_errors() {
    let result = commit_metadata::<u8>(
        Some(Err(Error::from_hresult(HRESULT(-1)))),
        |_| panic!("no thumbnail should be attached"),
        || Err(Error::from_hresult(HRESULT(-2))),
    );
    assert_eq!(result.unwrap_err().code(), HRESULT(-2));
}
