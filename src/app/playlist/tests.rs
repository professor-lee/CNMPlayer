use super::parse_playlist_page;
use cria::ApiResponse;
use serde_json::json;

#[test]
fn missing_songs_do_not_shift_the_next_id_window() {
    let response = ApiResponse {
        status: 200,
        body: json!({"code": "200", "songs": [{"id": 9, "name": "A"}, {"id": 3, "name": "B"}]}),
        cookie: Vec::new(),
    };
    let page = parse_playlist_page(&response, "p".into(), 100, 201).unwrap();
    assert_eq!(
        page.tracks
            .iter()
            .map(|track| track.id.as_deref())
            .collect::<Vec<_>>(),
        [Some("9"), Some("3")]
    );
    assert_eq!(page.next_offset, 200);
    assert!(page.has_more);
    let last = parse_playlist_page(&response, "p".into(), 200, 202).unwrap();
    assert_eq!(last.next_offset, 202);
    assert!(!last.has_more);
}

#[test]
fn an_empty_page_is_terminal_only_outside_the_snapshot() {
    let response = ApiResponse {
        status: 200,
        body: json!({
            "code": 200,
            "playlist": {"tracks": [{"id": 1, "name": "truncated first song"}]}
        }),
        cookie: Vec::new(),
    };
    assert!(parse_playlist_page(&response, "p".into(), 100, 150).is_err());
    let empty = ApiResponse {
        status: 200,
        body: json!({"code": 200, "songs": []}),
        cookie: Vec::new(),
    };
    assert!(parse_playlist_page(&empty, "p".into(), 100, 150).is_err());
    for (offset, total) in [(0, 0), (100, 100), (usize::MAX, 50)] {
        let page = parse_playlist_page(&empty, "p".into(), offset, total).unwrap();
        assert!(page.tracks.is_empty());
        assert_eq!(page.next_offset, total);
        assert!(!page.has_more);
    }
}

#[test]
fn a_rejected_page_does_not_consume_rows_from_the_response() {
    let response = ApiResponse {
        status: 200,
        body: json!({"code": "502", "songs": [{"id": 3, "name": "A"}]}),
        cookie: Vec::new(),
    };
    let failure = parse_playlist_page(&response, "p".into(), 0, 1);
    assert!(failure.is_err_and(|error| error.contains("502")));
}
