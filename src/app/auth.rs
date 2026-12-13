use super::App;
use super::Page;
use super::api::ApiState;
use super::owned_task::SharedTask;
use super::owned_task::peek_shared;
use super::owned_task::spawn_shared;
use super::response::parse_value_as_string;
use super::response::response_code;
use super::response::response_message;
use super::search_controller::SearchController;
use super::sidebar::HomeSidebarState;
use super::startup::StartupInit;
use super::startup_controller::StartupController;
use super::text::MAX_INPUT_LEN;
use super::text::lang_text;
use super::text::truncate_text;
use crate::data::config::Language;
use crate::data::persistence::PersistenceKey;
use crate::data::private_roam;
use crate::status;
use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;
use cria::ApiResponse;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

const LOGIN_REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const QR_POLL_INTERVAL: Duration = Duration::from_millis(1400);
const QR_RETRY_DELAY: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq)]
enum QrRefresh {
    Manual,
    Automatic,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoginAction {
    Refresh(QrRefresh),
    Poll,
    Credentials,
    Captcha,
}

impl LoginAction {
    fn is_automatic(self) -> bool {
        matches!(self, Self::Poll | Self::Refresh(QrRefresh::Automatic))
    }
}

#[derive(Clone)]
enum LoginUpdate {
    Qr(QrLoginCode),
    Expired,
    Waiting(&'static str),
    CaptchaSent(String),
    Success(String),
}

struct LoginTask {
    action: LoginAction,
    result: SharedTask<Result<(ApiState, LoginUpdate), String>>,
}

async fn run_login_request(
    mut attempt: ApiState,
    request: impl AsyncFnOnce(&mut ApiState) -> Result<LoginUpdate>,
    timeout: Duration,
    lang: Language,
) -> Result<(ApiState, LoginUpdate), String> {
    let outcome = compio::time::timeout(timeout, request(&mut attempt)).await;
    match outcome {
        Ok(Ok(update)) => Ok((attempt, update)),
        Ok(Err(error)) => Err(format!("{error:#}")),
        Err(_) => Err(lang_text(
            lang,
            "登录请求超时，请重试",
            "Login request timed out; please retry",
        )
        .to_owned()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoginMethod {
    Qr,
    Username,
    Phone,
}

pub(crate) struct LoginState {
    pub(crate) method: LoginMethod,
    pub(crate) focus_index: usize,
    pub(crate) username: String,
    pub(crate) password: String,
    pub(crate) phone: String,
    pub(crate) captcha: String,
    pub(crate) qr_key: String,
    pub(crate) qr_url: String,
    /// 上一次写进日志的二维码轮询结果；轮询每 1.4 秒一次，结果不变就不再重复写。
    qr_last_report: Option<String>,
    qr_last_poll_at: Option<Instant>,
    /// 过期后换码失败才计时；此时没有可轮询的 key。
    qr_retry_at: Option<Instant>,
    pending: Option<LoginTask>,
    /// 登出清档由持久化队列异步执行，重新登录时不能抢在清档前读回旧账号队列。
    allow_playback_restore: bool,
}

impl Default for LoginState {
    fn default() -> Self {
        Self {
            method: LoginMethod::Qr,
            focus_index: 0,
            username: String::new(),
            password: String::new(),
            phone: String::new(),
            captcha: String::new(),
            qr_key: String::new(),
            qr_url: String::new(),
            qr_last_report: None,
            qr_last_poll_at: None,
            qr_retry_at: None,
            pending: None,
            allow_playback_restore: true,
        }
    }
}

impl LoginState {
    fn set_method(&mut self, method: LoginMethod) {
        if self.method != method {
            self.pending = None;
            self.qr_retry_at = None;
            self.method = method;
            self.focus_index = 0;
        }
    }

    fn start(
        &mut self,
        action: LoginAction,
        api: &ApiState,
        lang: Language,
        request: impl AsyncFnOnce(&mut ApiState) -> Result<LoginUpdate> + 'static,
    ) {
        // 槽位本身就是代次。轮询不能抢占任何请求；重复提交不重复发短信或登录。
        // 显式换码则必须作废旧轮询，包括已经完成、尚未被 tick 取出的结果。
        if let Some(pending) = &self.pending
            && (action.is_automatic()
                || (pending.action == action && action != LoginAction::Refresh(QrRefresh::Manual)))
        {
            return;
        }
        match action {
            LoginAction::Refresh(mode) => {
                if mode == QrRefresh::Manual || self.qr_retry_at.is_none() {
                    self.qr_last_report = None;
                }
                self.qr_key.clear();
                self.qr_url.clear();
                self.qr_last_poll_at = None;
                self.qr_retry_at = None;
            }
            LoginAction::Poll => self.qr_last_poll_at = Some(Instant::now()),
            LoginAction::Credentials | LoginAction::Captcha => {}
        }
        let attempt = api.login_attempt();
        let result = spawn_shared(
            Box::pin(async move {
                Some(run_login_request(attempt, request, LOGIN_REQUEST_TIMEOUT, lang).await)
            }),
            api.wake_signal(),
        );
        self.pending = Some(LoginTask { action, result });
    }

    fn take_ready(&mut self, api: &ApiState) -> Option<(LoginAction, Result<LoginUpdate, String>)> {
        let pending = self.pending.as_ref()?;
        let action = pending.action;
        let result = match peek_shared(&pending.result)? {
            Ok((attempt, update)) => {
                api.accept_login_cookies(attempt);
                Ok(update.clone())
            }
            Err(error) => {
                if action == LoginAction::Refresh(QrRefresh::Automatic) {
                    self.qr_retry_at = Some(Instant::now() + QR_RETRY_DELAY);
                }
                Err(error.clone())
            }
        };
        self.pending = None;
        Some((action, result))
    }

    fn qr_retry_due(&self, now: Instant) -> bool {
        self.method == LoginMethod::Qr
            && self.pending.is_none()
            && self.qr_retry_at.is_some_and(|deadline| now >= deadline)
    }

    fn qr_poll_due(&self, now: Instant) -> bool {
        self.method == LoginMethod::Qr
            && self.pending.is_none()
            && !self.qr_key.trim().is_empty()
            && self
                .qr_last_poll_at
                .is_none_or(|last| now.saturating_duration_since(last) >= QR_POLL_INTERVAL)
    }

    fn invalidate_edited_request(&mut self) {
        // 输入验证码不应取消正在发送的短信；修改手机号则必须作废旧收件人的结果。
        if self.focus_index != 1
            || !self
                .pending
                .as_ref()
                .is_some_and(|task| task.action == LoginAction::Captcha)
        {
            self.pending = None;
        }
    }

    /// 轮询结果与上次不同（或换了新二维码）时返回 true 并记下它。
    fn qr_result_changed(&mut self, text: &str) -> bool {
        if self.qr_last_report.as_deref() == Some(text) {
            return false;
        }
        self.qr_last_report = Some(text.to_string());
        true
    }

    fn field_count(&self) -> usize {
        match self.method {
            LoginMethod::Qr => 2,
            LoginMethod::Username => 3,
            LoginMethod::Phone => 4,
        }
    }

    fn next_focus(&mut self) {
        let total = self.field_count();
        if total == 0 {
            return;
        }
        self.focus_index = (self.focus_index + 1) % total;
    }

    fn prev_focus(&mut self) {
        let total = self.field_count();
        if total == 0 {
            return;
        }
        self.focus_index = if self.focus_index == 0 {
            total - 1
        } else {
            self.focus_index - 1
        };
    }

    fn is_input_focused(&self) -> bool {
        match self.method {
            LoginMethod::Qr => false,
            LoginMethod::Username => self.focus_index <= 1,
            LoginMethod::Phone => self.focus_index <= 1,
        }
    }

    fn active_input_mut(&mut self) -> Option<&mut String> {
        match self.method {
            LoginMethod::Qr => None,
            LoginMethod::Username => match self.focus_index {
                0 => Some(&mut self.username),
                1 => Some(&mut self.password),
                _ => None,
            },
            LoginMethod::Phone => match self.focus_index {
                0 => Some(&mut self.phone),
                1 => Some(&mut self.captcha),
                _ => None,
            },
        }
    }

    fn push_char(&mut self, ch: char) {
        if ch.is_control() || !self.is_input_focused() {
            return;
        }
        if let Some(value) = self.active_input_mut()
            && value.chars().count() < MAX_INPUT_LEN
        {
            value.push(ch);
            self.invalidate_edited_request();
        }
    }

    fn pop_char(&mut self) {
        if !self.is_input_focused() {
            return;
        }
        if let Some(value) = self.active_input_mut()
            && value.pop().is_some()
        {
            self.invalidate_edited_request();
        }
    }
}

fn extract_qr_key(response: &ApiResponse) -> String {
    for pointer in ["/data/unikey", "/data/uniKey", "/unikey", "/uniKey"] {
        if let Some(value) = response
            .body
            .pointer(pointer)
            .and_then(|value| value.as_str())
            && !value.trim().is_empty()
        {
            return value.to_string();
        }
    }
    String::new()
}

fn extract_qr_url(response: &ApiResponse) -> String {
    for pointer in ["/data/qrurl", "/data/qrUrl", "/qrurl", "/qrUrl"] {
        if let Some(value) = response
            .body
            .pointer(pointer)
            .and_then(|value| value.as_str())
            && !value.trim().is_empty()
        {
            return value.to_string();
        }
    }
    String::new()
}

/// 账号档案：uid / 昵称 /「我喜欢的音乐」歌单 id。
#[derive(Clone)]
pub(super) struct AccountProfile {
    pub(super) uid: String,
    pub(super) name: Option<String>,
    pub(super) liked_playlist_id: Option<String>,
}

/// 当前账号档案：`user/account`，失败时回退 `login/status`。
pub(super) async fn fetch_account_profile(
    api: &mut ApiState,
    lang: Language,
) -> Result<AccountProfile> {
    let account = match api.user_account().await {
        Ok(response) => response,
        Err(_) => api.login_status().await?,
    };
    let code = response_code(&account);
    if code != 200 {
        return Err(anyhow!(
            "{}({}): {}",
            lang_text(lang, "账号信息请求失败", "Failed to fetch account profile"),
            code,
            response_message(&account)
        ));
    }

    let uid = extract_current_user_id(&account).ok_or_else(|| {
        anyhow!(lang_text(
            lang,
            "未找到当前用户 ID",
            "Current user id not found"
        ))
    })?;

    Ok(AccountProfile {
        uid,
        name: extract_current_user_name(&account),
        liked_playlist_id: extract_liked_playlist_id(&account),
    })
}

/// 会员音质权限：先查 `vip/info/v2`，未命中再回退 `vip/info`。
pub(super) async fn fetch_vip_unlocked(api: &mut ApiState) -> bool {
    let mut unlocked = false;

    if let Ok(response) = api.vip_info_v2().await {
        unlocked = response_indicates_vip(&response);
    }

    if !unlocked && let Ok(response) = api.vip_info().await {
        unlocked = response_indicates_vip(&response);
    }

    unlocked
}

/// 扫码登录二维码：key 与二维码链接。
#[derive(Clone)]
pub(super) struct QrLoginCode {
    pub(super) key: String,
    pub(super) url: String,
}

pub(super) async fn fetch_qr_login_code(api: &mut ApiState, lang: Language) -> Result<QrLoginCode> {
    let key_resp = api
        .login_qr_key()
        .await
        .with_context(|| lang_text(lang, "二维码 key 获取失败", "Failed to fetch QR login key"))?;

    let key = extract_qr_key(&key_resp);
    if key.is_empty() {
        bail!(lang_text(
            lang,
            "二维码 key 为空，请重试",
            "Empty QR login key, please retry"
        ));
    }

    let qr_resp = api
        .login_qr_create(&key)
        .await
        .with_context(|| lang_text(lang, "二维码创建失败", "Failed to create QR login code"))?;

    Ok(QrLoginCode {
        key,
        url: extract_qr_url(&qr_resp),
    })
}

pub(super) fn extract_current_user_id(response: &ApiResponse) -> Option<String> {
    for pointer in [
        "/profile/userId",
        "/data/profile/userId",
        "/account/id",
        "/data/account/id",
    ] {
        if let Some(value) = response.body.pointer(pointer)
            && let Some(id) = parse_value_as_string(Some(value))
            && !id.trim().is_empty()
        {
            return Some(id);
        }
    }

    None
}

pub(super) fn extract_liked_playlist_id(response: &ApiResponse) -> Option<String> {
    for pointer in [
        "/profile/playlistId",
        "/data/profile/playlistId",
        "/profile/likesPlaylistId",
        "/data/profile/likesPlaylistId",
    ] {
        if let Some(value) = response.body.pointer(pointer)
            && let Some(id) = parse_value_as_string(Some(value))
            && !id.trim().is_empty()
        {
            return Some(id);
        }
    }

    None
}

pub(super) fn extract_current_user_name(response: &ApiResponse) -> Option<String> {
    for pointer in [
        "/profile/nickname",
        "/data/profile/nickname",
        "/account/userName",
        "/data/account/userName",
    ] {
        if let Some(name) = response
            .body
            .pointer(pointer)
            .and_then(|value| value.as_str())
        {
            let name = name.trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }

    None
}

fn response_indicates_vip(response: &ApiResponse) -> bool {
    let code = response
        .body
        .get("code")
        .and_then(|value| value.as_i64())
        .unwrap_or(response.status);
    if code != 200 {
        return false;
    }

    let root = response.body.get("data").unwrap_or(&response.body);
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;

    for pointer in [
        "/redVipLevel",
        "/redplusLevel",
        "/musicPackage/vipCode",
        "/associator/vipCode",
        "/musicVipLevel",
    ] {
        if root
            .pointer(pointer)
            .and_then(|value| value.as_i64())
            .unwrap_or(0)
            > 0
        {
            return true;
        }
    }

    for pointer in [
        "/vipStatus",
        "/musicPackage/isSign",
        "/associator/isSign",
        "/isVip",
    ] {
        if root
            .pointer(pointer)
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
        {
            return true;
        }
    }

    let music_expire = root
        .pointer("/musicPackage/expireTime")
        .and_then(|value| value.as_i64())
        .unwrap_or(0);
    if music_expire > now_ms {
        return true;
    }

    let associator_expire = root
        .pointer("/associator/expireTime")
        .and_then(|value| value.as_i64())
        .unwrap_or(0);
    associator_expire > now_ms
}

impl App {
    pub(super) fn handle_login_key(&mut self, key: KeyEvent) {
        use crate::data::keymap::{
            KEY_LOGIN_ACCOUNT, KEY_LOGIN_PHONE, KEY_LOGIN_QR, keybind_matches,
        };
        if keybind_matches(KEY_LOGIN_QR, key) {
            self.login.set_method(LoginMethod::Qr);
            self.refresh_qr_login(QrRefresh::Manual);
            return;
        }
        if keybind_matches(KEY_LOGIN_ACCOUNT, key) {
            self.login.set_method(LoginMethod::Username);
            return;
        }
        if keybind_matches(KEY_LOGIN_PHONE, key) {
            self.login.set_method(LoginMethod::Phone);
            return;
        }
        match key.code {
            KeyCode::Tab | KeyCode::Down => self.login.next_focus(),
            KeyCode::BackTab | KeyCode::Up => self.login.prev_focus(),
            KeyCode::Enter => self.submit_login_action(),
            KeyCode::Backspace => self.login.pop_char(),
            KeyCode::Char(ch) if matches!(ch, 'q' | 'Q') => {
                if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT {
                    let typing_username_or_password =
                        self.login.method == LoginMethod::Username && self.login.focus_index <= 1;
                    if typing_username_or_password {
                        self.login.push_char(ch);
                    } else {
                        self.should_quit = true;
                    }
                }
            }
            KeyCode::Char(ch)
                if (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT) =>
            {
                self.login.push_char(ch);
            }
            _ => {}
        }
    }

    pub(super) fn logout_to_login(&mut self) {
        self.cancel_page_transition();
        // 先丢弃旧代任务与事件通道，再清除共享会话。reset_pages 同时取消首页刷新。
        self.startup = StartupController::detached();
        self.login = LoginState {
            allow_playback_restore: false,
            ..LoginState::default()
        };
        self.downloads.pending_intents.invalidate_session();
        self.close_overlay();
        self.page = Page::Login;
        self.search_return_page = Page::Home;
        self.input.search_box_input.clear();
        self.settings.reset_navigation();
        self.session_cookie = None;
        self.api.clear_cookie();
        self.clear_persisted_session();
        self.clear_playback_memory();
        let _ = self
            .persistence
            .enqueue_latest(PersistenceKey::PrivateRoam, private_roam::clear);
        self.browse.reset_pages();
        let _ = self.cover_fetch_tx.send(None);
        let _ = self.lyric_fetch_tx.send(None);
        self.cover_fetch_generation = self.cover_fetch_generation.wrapping_add(1);
        self.lyric_fetch_generation = self.lyric_fetch_generation.wrapping_add(1);
        self.cover_fetch_inflight_url = None;
        self.lyric_fetch_inflight_song_id = None;
        self.vip_audio_unlocked = false;

        self.search = SearchController::default();
        // 登出同样要作废在途拉取：它们带着上一账号的 cookie 落地，会把已清空的
        // 状态写回旧账号的数据（同 `apply_playlist_fetch` 的规则）。
        self.browse.playlist_fetch = None;
        self.browse.author_fetch = None;
        self.playlist_section_return_snapshot = None;
        self.last_global_hotkey_at = None;
        self.last_content_click = None;
        self.clear_content_hits();
        self.playback.audio_player.stop();
        self.playback.now_playing = None;
        self.playback.clear_like_state();
        self.playback.clear_queue();

        self.refresh_qr_login(QrRefresh::Manual);
    }

    fn submit_login_action(&mut self) {
        match (self.login.method, self.login.focus_index) {
            (LoginMethod::Qr, 0) => self.refresh_qr_login(QrRefresh::Manual),
            (LoginMethod::Qr, _) => self.check_qr_status_and_login(),
            (_, 0 | 1) => self.login.next_focus(),
            (LoginMethod::Username, _) => self.submit_username_login(),
            (LoginMethod::Phone, 2) => self.send_phone_captcha(),
            (LoginMethod::Phone, _) => self.submit_phone_login(),
        }
    }

    fn refresh_qr_login(&mut self, mode: QrRefresh) {
        let lang = self.config.language;
        self.login.start(
            LoginAction::Refresh(mode),
            &self.api,
            lang,
            async move |api| fetch_qr_login_code(api, lang).await.map(LoginUpdate::Qr),
        );
    }

    /// 应用一个刚拿到的登录二维码（手动刷新与启动初始化共用）。
    pub(super) fn apply_qr_login_code(&mut self, code: QrLoginCode) {
        self.login.qr_key = code.key;
        self.login.qr_url = code.url;
        self.login.qr_last_report = None;
        self.login.qr_last_poll_at = None;
        self.login.qr_retry_at = None;
        status::info(if self.login.qr_url.is_empty() {
            self.lang_text(
                "二维码已刷新，请按 Enter 轮询状态",
                "QR code refreshed; press Enter to check its status",
            )
            .to_owned()
        } else {
            format!(
                "{}: {}",
                self.lang_text("二维码已刷新", "QR code refreshed"),
                truncate_text(&self.login.qr_url, 48)
            )
        });
    }

    fn check_qr_status_and_login(&mut self) {
        if self.login.pending.is_some() {
            return;
        }
        if self.login.qr_key.trim().is_empty() {
            status::info(self.lang_text(
                "请先按 Enter 刷新二维码",
                "Press Enter to refresh the QR code first",
            ));
            return;
        }
        let key = self.login.qr_key.clone();
        let lang = self.config.language;
        self.login
            .start(LoginAction::Poll, &self.api, lang, async move |api| {
                let response = api.login_qr_check(&key).await.with_context(|| {
                    lang_text(lang, "轮询二维码失败", "QR code status check failed")
                })?;
                match response_code(&response) {
                    800 => Ok(LoginUpdate::Expired),
                    801 => Ok(LoginUpdate::Waiting(lang_text(
                        lang,
                        "等待扫码",
                        "Waiting for QR scan",
                    ))),
                    802 => Ok(LoginUpdate::Waiting(lang_text(
                        lang,
                        "已扫码，等待确认",
                        "Scanned; waiting for confirmation",
                    ))),
                    803 | 200 => Ok(LoginUpdate::Success(
                        lang_text(lang, "二维码登录成功", "QR login successful").to_owned(),
                    )),
                    code => bail!(
                        "{}({code}): {}",
                        lang_text(lang, "二维码状态异常", "Unexpected QR code status"),
                        response_message(&response)
                    ),
                }
            });
    }

    fn submit_username_login(&mut self) {
        let username = self.login.username.trim();
        if username.is_empty() || self.login.password.trim().is_empty() {
            status::info(self.lang_text("请填写用户名和密码", "Enter your username and password"));
            return;
        }
        let username = username.to_owned();
        let password = self.login.password.clone();
        let lang = self.config.language;
        self.login.start(
            LoginAction::Credentials,
            &self.api,
            lang,
            async move |api| {
                let response = api
                    .login_email(&username, &password)
                    .await
                    .with_context(|| lang_text(lang, "登录失败", "Login failed"))?;
                credential_result(&response, lang)
            },
        );
    }

    fn send_phone_captcha(&mut self) {
        let phone = self.login.phone.trim();
        if phone.is_empty() {
            status::info(self.lang_text("请输入手机号", "Enter your phone number"));
            return;
        }
        let phone = phone.to_owned();
        let lang = self.config.language;
        self.login
            .start(LoginAction::Captcha, &self.api, lang, async move |api| {
                let failure = lang_text(
                    lang,
                    "验证码发送失败",
                    "Failed to send the verification code",
                );
                let response = api.captcha_sent(&phone).await.context(failure)?;
                let code = response_code(&response);
                if code != 200 {
                    bail!("{failure}({code}): {}", response_message(&response));
                }
                Ok(LoginUpdate::CaptchaSent(phone))
            });
    }

    fn submit_phone_login(&mut self) {
        let phone = self.login.phone.trim();
        let captcha = self.login.captcha.trim();
        if phone.is_empty() || captcha.is_empty() {
            status::info(self.lang_text(
                "请填写手机号和验证码",
                "Enter your phone number and verification code",
            ));
            return;
        }
        let phone = phone.to_owned();
        let captcha = captcha.to_owned();
        let lang = self.config.language;
        self.login.start(
            LoginAction::Credentials,
            &self.api,
            lang,
            async move |api| {
                let response = api
                    .login_phone_captcha(&phone, &captcha)
                    .await
                    .with_context(|| lang_text(lang, "手机号登录失败", "Phone login failed"))?;
                credential_result(&response, lang)
            },
        );
    }

    pub(super) fn tick_login(&mut self) {
        if let Some((action, result)) = self.login.take_ready(&self.api) {
            match result {
                Err(error) => {
                    if !action.is_automatic() || self.login.qr_result_changed(&error) {
                        status::error(error);
                    }
                }
                Ok(LoginUpdate::Qr(code)) => self.apply_qr_login_code(code),
                Ok(LoginUpdate::Expired) => {
                    status::info(self.lang_text(
                        "二维码已过期，正在自动刷新",
                        "QR code expired; refreshing automatically",
                    ));
                    self.refresh_qr_login(QrRefresh::Automatic);
                }
                Ok(LoginUpdate::Waiting(text)) => {
                    if self.login.qr_result_changed(text) {
                        status::info(text);
                    }
                }
                Ok(LoginUpdate::CaptchaSent(phone)) => {
                    status::info(format!(
                        "{} {phone}",
                        self.lang_text("验证码已发送到", "Verification code sent to")
                    ));
                }
                Ok(LoginUpdate::Success(text)) => {
                    self.mark_login_success(&text);
                    return;
                }
            }
        }
        let now = Instant::now();
        if self.login.qr_retry_due(now) {
            self.refresh_qr_login(QrRefresh::Automatic);
        } else if self.login.qr_poll_due(now) {
            self.check_qr_status_and_login();
        }
    }

    /// 应用账号档案（侧边栏用户名 / uid / 我喜欢歌单 id）。
    pub(super) fn apply_account_profile(&mut self, profile: AccountProfile) {
        self.browse.home_sidebar.user_id = Some(profile.uid);
        self.browse.home_sidebar.liked_playlist_id = profile.liked_playlist_id;
        if let Some(name) = profile.name {
            self.browse.home_sidebar.user_name = name;
        }
    }

    fn mark_login_success(&mut self, text: &str) {
        self.session_cookie = self.api.session_cookie();
        self.persist_session_cookie();
        self.browse.home_sidebar = HomeSidebarState::default();
        self.playlist_section_return_snapshot = None;
        let mut config = self.config.clone();
        config.playback_memory &= self.login.allow_playback_restore;
        self.login = LoginState::default();
        let roam = (!self.private_roam_refreshed_today()).then_some(self.browse.private_roam.mode);
        self.startup.init = StartupInit::after_login(config, self.api.clone(), roam);
        self.begin_startup_loading(Page::Home);
        status::info(text);
    }
}

fn credential_result(response: &ApiResponse, lang: Language) -> Result<LoginUpdate> {
    let code = response_code(response);
    if code != 200 {
        bail!(
            "{}({code}): {}",
            lang_text(lang, "登录失败", "Login failed"),
            response_message(response)
        );
    }
    let nickname = response.body["profile"]["nickname"]
        .as_str()
        .unwrap_or_else(|| lang_text(lang, "用户", "User"));
    Ok(LoginUpdate::Success(format!(
        "{}{nickname}",
        lang_text(lang, "欢迎回来，", "Welcome back, ")
    )))
}

#[cfg(test)]
mod tests;
