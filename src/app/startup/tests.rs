use super::super::startup::check_latest_release;
use super::super::startup::load_playback_memory;
use super::super::startup::newer_release;
use super::super::startup::step;
use crate::data::config::Language;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;
use std::time::Instant;

#[test]
fn release_order_ignores_build_metadata_and_excludes_unstable_or_invalid_tags() {
    for (tag, expected) in [
        ("v1.10.0", Some("1.10.0")),
        ("2.0.0+build.1", Some("2.0.0")),
        ("1.9.3", None),
        ("v1.9.3+z", None),
        ("1.9.2", None),
        ("v2.0.0-rc.1", None),
        ("v1.10", None),
        ("vv2.0.0", None),
        ("v02.0.0", None),
    ] {
        let body = format!(r#"{{"tag_name":"{tag}","draft":false,"prerelease":false}}"#);
        assert_eq!(
            newer_release("1.9.3", body.as_bytes()).as_deref(),
            expected,
            "{tag}"
        );
    }
}

#[test]
fn malformed_or_unpublished_releases_do_not_announce_updates() {
    for body in [
        "not json",
        r#"["v2.0.0",false,false]"#,
        r#"{"message":"rate limit exceeded"}"#,
        r#"{"tag_name":"v2.0.0","draft":false}"#,
        r#"{"tag_name":"v2.0.0","draft":true,"prerelease":false}"#,
        r#"{"tag_name":"v2.0.0","draft":false,"prerelease":true}"#,
        r#"{"tag_name":"v2.0.0","draft":false,"prerelease":"false"}"#,
    ] {
        assert_eq!(newer_release("1.0.0", body.as_bytes()), None, "{body}");
    }
}

async fn local_release_check(status: &str, slow: bool) -> Option<String> {
    use compio::io::{AsyncRead, AsyncWriteExt};
    use std::io::ErrorKind;
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/releases/latest", listener.local_addr().unwrap());
    let server = compio::net::TcpListener::from_std(listener.try_clone().unwrap()).unwrap();
    let serve = async {
        let (mut socket, _) = server.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let read = socket.read(Vec::with_capacity(1024)).await;
            let n = read.0.unwrap();
            assert_ne!(n, 0);
            request.extend_from_slice(&read.1[..n]);
        }
        let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
        assert!(request.starts_with("get /releases/latest http/1.1\r\n"));
        assert!(request.contains("\r\nuser-agent: cnmplayer/"));
        for header in ["cookie", "authorization", "referer"] {
            assert!(!request.contains(&format!("\r\n{header}:")));
        }

        let body = br#"{"tag_name":"v1.10.0","draft":false,"prerelease":false}"#;
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        if slow {
            compio::time::sleep(Duration::from_millis(200)).await;
        }
        socket.write_all(head.into_bytes()).await.0.unwrap();
        if slow {
            compio::time::sleep(Duration::from_millis(200)).await;
        }
        // 客户端超时或拒绝非 200 后，服务端写正文可能遇到已关闭的连接。
        let _ = socket.write_all(body.as_slice()).await;
    };
    let check = check_latest_release(
        cyper::Client::builder().no_proxy(),
        &url,
        "1.9.0",
        Duration::from_millis(300),
    );
    let (result, ()) = compio::time::timeout(Duration::from_secs(2), async {
        futures::join!(check, serve)
    })
    .await
    .expect("版本检查或本地服务器未结束");
    listener.set_nonblocking(true).unwrap();
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    result
}

#[compio::test]
async fn release_request_is_anonymous_and_never_retries_or_follows_redirects() {
    assert_eq!(
        local_release_check("200 OK", false).await.as_deref(),
        Some("1.10.0")
    );
    for status in ["503 Unavailable", "302 Found\r\nLocation: /follow"] {
        assert_eq!(local_release_check(status, false).await, None);
    }
}

#[compio::test]
async fn release_deadline_does_not_restart_when_headers_arrive() {
    // 两段各自都在 300ms 内，但从发起请求到读完正文的总时长超出预算。
    assert_eq!(local_release_check("200 OK", true).await, None);
}

#[compio::test]
async fn exhausted_startup_budget_does_not_start_restore() {
    let entered = Cell::new(false);
    let result = step(Instant::now(), async {
        entered.set(true);
    })
    .await;
    assert!(result.is_none());
    assert!(!entered.get());
}

#[compio::test]
async fn restore_uses_remaining_budget_and_drops_pending_work() {
    struct Pending(Rc<Cell<bool>>);
    impl Drop for Pending {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }
    let dropped = Rc::new(Cell::new(false));
    let pending = Pending(dropped.clone());
    let result = step(Instant::now() + Duration::from_millis(20), async move {
        let _pending = pending;
        std::future::pending::<()>().await;
    })
    .await;
    assert!(result.is_none());
    assert!(dropped.get());
}

#[compio::test]
async fn exhausted_restore_deadline_returns_a_localized_failure_before_disk_access() {
    for (lang, expected) in [
        (Language::Zh, "播放记忆恢复超时"),
        (Language::En, "Playback memory restore timed out"),
    ] {
        let result = load_playback_memory(Instant::now(), lang).await;
        assert!(matches!(result, Err(error) if error.starts_with(expected)));
    }
}
