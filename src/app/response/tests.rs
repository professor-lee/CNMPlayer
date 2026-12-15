use super::response_code;
use super::response_message;
use super::toggle_result;
use cria::ApiResponse;
use serde_json::json;

#[test]
fn normalized_success_does_not_confirm_rejected_likes_or_subscriptions() {
    let rejected = ApiResponse {
        status: 200,
        body: json!({"code": "502"}),
        cookie: Vec::new(),
    };
    assert_eq!(toggle_result(Ok(rejected)), Err("502".into()));
    let missing = ApiResponse {
        status: 503,
        body: json!({}),
        cookie: Vec::new(),
    };
    assert_eq!(response_code(&missing), 503);
}

#[test]
fn blank_error_fields_do_not_hide_the_reason_or_localized_fallback() {
    let mut response = ApiResponse {
        status: 500,
        body: json!({"msg": "  ", "message": "storage full"}),
        cookie: Vec::new(),
    };
    assert_eq!(response_message(&response), "storage full");
    response.body["message"] = json!("");
    assert!(matches!(
        response_message(&response).as_str(),
        "未知错误" | "Unknown error"
    ));
}
