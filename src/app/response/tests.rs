use super::response_message;
use cria::ApiResponse;
use serde_json::json;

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
