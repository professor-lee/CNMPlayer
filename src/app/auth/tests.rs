use super::LoginAction;
use super::LoginMethod;
use super::LoginState;
use super::LoginUpdate;
use super::QR_POLL_INTERVAL;
use super::QR_RETRY_DELAY;
use super::QrLoginCode;
use super::QrRefresh;
use super::credential_result;
use super::qr_poll_result;
use super::response_indicates_vip;
use super::run_login_request;
use crate::app::api::ApiState;
use crate::data::config::Language;
use compio::time::timeout;
use cria::ApiResponse;
use cyper::Client;
use futures::channel::oneshot;
use serde_json::json;
use std::time::Duration;
use std::time::Instant;

#[test]
fn string_qr_states_do_not_log_in_early() {
    let poll = |code: &str| {
        qr_poll_result(
            &ApiResponse {
                status: 200,
                body: json!({"code": code}),
                cookie: Vec::new(),
            },
            Language::En,
        )
    };
    assert!(matches!(poll("800"), Ok(LoginUpdate::Expired)));
    for code in ["801", "802"] {
        assert!(matches!(poll(code), Ok(LoginUpdate::Waiting(_))));
    }
    assert!(matches!(poll("803"), Ok(LoginUpdate::Success(_))));
}

#[test]
fn rejected_login_and_vip_responses_override_normalized_status() {
    let rejected = ApiResponse {
        status: 200,
        body: json!({"code": "401", "data": {"isVip": true}}),
        cookie: Vec::new(),
    };
    assert!(credential_result(&rejected, Language::En).is_err());
    assert!(!response_indicates_vip(&rejected));
}

fn api(cookie: Option<&str>) -> ApiState {
    ApiState::new(
        cookie.map(str::to_owned),
        Client::builder().no_proxy().build().unwrap(),
    )
    .unwrap()
}

async fn wait_ready(api: &ApiState) {
    timeout(Duration::from_secs(1), api.wake_signal().wait())
        .await
        .unwrap();
}

#[compio::test]
async fn completed_poll_cannot_log_in_after_explicit_refresh() {
    let current = api(None);
    let other_worker = current.clone();
    let mut login = LoginState {
        qr_key: "old".to_owned(),
        ..LoginState::default()
    };
    login.start(LoginAction::Poll, &current, Language::En, async |attempt| {
        attempt.accept_login_cookies(&api(Some("MUSIC_U=obsolete")));
        Ok(LoginUpdate::Success("old".to_owned()))
    });
    wait_ready(&current).await;
    assert!(other_worker.session_cookie().is_none());
    let refresh = LoginAction::Refresh(QrRefresh::Manual);
    login.start(refresh, &current, Language::En, async |_| {
        Ok(LoginUpdate::Qr(QrLoginCode {
            key: "new".to_owned(),
            url: String::new(),
        }))
    });
    assert!(!login.qr_poll_due(Instant::now() + QR_POLL_INTERVAL));
    wait_ready(&current).await;
    assert!(
        matches!(login.take_ready(&current), Some((action, Ok(LoginUpdate::Qr(code)))) if action == refresh && code.key == "new")
    );
    assert!(other_worker.session_cookie().is_none());
    assert!(login.take_ready(&current).is_none());
}

async fn fail_refresh(login: &mut LoginState, current: &ApiState, mode: QrRefresh) -> String {
    login.start(
        LoginAction::Refresh(mode),
        current,
        Language::En,
        async |_| anyhow::bail!("offline"),
    );
    wait_ready(current).await;
    let Some((LoginAction::Refresh(actual), Err(error))) = login.take_ready(current) else {
        panic!("expected a failed refresh");
    };
    assert!(actual == mode);
    error
}

#[compio::test]
async fn expired_qr_retries_without_polling_the_old_key_or_repeating_errors() {
    let current = api(None);
    let mut login = LoginState {
        qr_key: "expired".to_owned(),
        qr_url: "old".to_owned(),
        ..LoginState::default()
    };
    for first in [true, false] {
        let before = Instant::now();
        let error = fail_refresh(&mut login, &current, QrRefresh::Automatic).await;
        assert_eq!(login.qr_result_changed(&error), first);
        assert!(login.qr_key.is_empty() && login.qr_url.is_empty());
        let deadline = login.qr_retry_at.unwrap();
        assert!(deadline >= before + QR_RETRY_DELAY);
        assert!(!login.qr_retry_due(deadline - Duration::from_millis(1)));
        assert!(login.qr_retry_due(deadline));
        assert!(!login.qr_poll_due(deadline));
    }
    let renew = LoginAction::Refresh(QrRefresh::Automatic);
    login.start(renew, &current, Language::En, async |_| {
        Ok(LoginUpdate::Qr(QrLoginCode {
            key: "replacement".to_owned(),
            url: String::new(),
        }))
    });
    wait_ready(&current).await;
    let later = Instant::now() + QR_RETRY_DELAY;
    assert!(!login.qr_retry_due(later));
    let Some((_, Ok(LoginUpdate::Qr(code)))) = login.take_ready(&current) else {
        panic!("expected the replacement QR code");
    };
    assert_eq!(code.key, "replacement");
    assert!(!login.qr_retry_due(later));
}

#[compio::test]
async fn switching_methods_or_refreshing_manually_cancels_qr_retry() {
    let current = api(None);
    let mut login = LoginState::default();
    fail_refresh(&mut login, &current, QrRefresh::Automatic).await;
    login.set_method(LoginMethod::Phone);
    login.set_method(LoginMethod::Qr);
    assert!(!login.qr_retry_due(Instant::now() + QR_RETRY_DELAY));

    fail_refresh(&mut login, &current, QrRefresh::Automatic).await;
    fail_refresh(&mut login, &current, QrRefresh::Manual).await;
    assert!(!login.qr_retry_due(Instant::now() + QR_RETRY_DELAY));
}

#[compio::test]
async fn only_current_success_updates_existing_worker_cookie_on_consumption() {
    let current = api(None);
    let worker = current.clone();
    let mut login = LoginState::default();
    login.set_method(LoginMethod::Username);
    login.start(
        LoginAction::Credentials,
        &current,
        Language::En,
        async |attempt| {
            attempt.accept_login_cookies(&api(Some("MUSIC_U=first")));
            Ok(LoginUpdate::Success("first".to_owned()))
        },
    );
    wait_ready(&current).await;
    login.push_char('x');
    assert!(login.take_ready(&current).is_none());
    assert!(worker.session_cookie().is_none());
    login.start(
        LoginAction::Credentials,
        &current,
        Language::En,
        async |attempt| {
            attempt.accept_login_cookies(&api(Some("MUSIC_U=second")));
            Ok(LoginUpdate::Success("second".to_owned()))
        },
    );
    wait_ready(&current).await;
    assert!(worker.session_cookie().is_none());
    assert!(
        matches!(login.take_ready(&current), Some((LoginAction::Credentials, Ok(LoginUpdate::Success(name)))) if name == "second")
    );
    assert_eq!(worker.session_cookie().as_deref(), Some("MUSIC_U=second"));
}

#[compio::test]
async fn slow_poll_is_single_flight_and_method_change_cancels_it() {
    let current = api(None);
    let mut login = LoginState {
        qr_key: "key".to_owned(),
        ..LoginState::default()
    };
    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel::<()>();
    login.start(LoginAction::Poll, &current, Language::En, async move |_| {
        let _ = started_tx.send(());
        let _ = release_rx.await;
        Ok(LoginUpdate::Waiting("first"))
    });
    started_rx.await.unwrap();
    assert!(login.take_ready(&current).is_none());
    assert!(!login.qr_poll_due(Instant::now() + QR_POLL_INTERVAL));
    login.start(LoginAction::Poll, &current, Language::En, async |_| {
        Ok(LoginUpdate::Expired)
    });
    release_tx.send(()).unwrap();
    wait_ready(&current).await;
    assert!(matches!(
        login.take_ready(&current),
        Some((LoginAction::Poll, Ok(LoginUpdate::Waiting("first"))))
    ));
    let last = login.qr_last_poll_at.unwrap();
    assert!(!login.qr_poll_due(last + QR_POLL_INTERVAL - Duration::from_millis(1)));
    assert!(login.qr_poll_due(last + QR_POLL_INTERVAL));
    let (started_tx, started_rx) = oneshot::channel();
    let (mut drop_tx, drop_rx) = oneshot::channel::<()>();
    login.start(LoginAction::Poll, &current, Language::En, async move |_| {
        let _ = started_tx.send(());
        let _ = drop_rx.await;
        Ok(LoginUpdate::Expired)
    });
    started_rx.await.unwrap();
    login.set_method(LoginMethod::Phone);
    timeout(Duration::from_secs(1), drop_tx.cancellation())
        .await
        .unwrap();
    assert!(login.take_ready(&current).is_none());
    assert!(!login.qr_poll_due(last + QR_POLL_INTERVAL));
}

#[compio::test]
async fn repeated_captcha_is_coalesced_and_changing_phone_invalidates_it() {
    let current = api(None);
    let mut login = LoginState::default();
    login.set_method(LoginMethod::Phone);
    login.start(LoginAction::Captcha, &current, Language::Zh, async |_| {
        Ok(LoginUpdate::CaptchaSent("first".to_owned()))
    });
    login.start(LoginAction::Captcha, &current, Language::Zh, async |_| {
        Ok(LoginUpdate::CaptchaSent("duplicate".to_owned()))
    });
    wait_ready(&current).await;
    login.focus_index = 1;
    login.push_char('5');
    assert!(
        matches!(login.take_ready(&current), Some((LoginAction::Captcha, Ok(LoginUpdate::CaptchaSent(phone)))) if phone == "first")
    );
    login.start(LoginAction::Captcha, &current, Language::Zh, async |_| {
        Ok(LoginUpdate::CaptchaSent("old".to_owned()))
    });
    wait_ready(&current).await;
    login.focus_index = 0;
    login.push_char('1');
    assert!(login.take_ready(&current).is_none());
}

#[compio::test]
async fn timeout_drops_isolated_cookie_and_reports_selected_language() {
    let current = api(None);
    for (language, expected) in [
        (Language::Zh, "登录请求超时"),
        (Language::En, "Login request timed out"),
    ] {
        let outcome = run_login_request(
            current.login_attempt(),
            async |attempt| {
                attempt.accept_login_cookies(&api(Some("MUSIC_U=discarded")));
                std::future::pending().await
            },
            Duration::from_millis(5),
            language,
        )
        .await;
        assert!(matches!(outcome, Err(message) if message.starts_with(expected)));
        assert!(current.session_cookie().is_none());
    }
}
