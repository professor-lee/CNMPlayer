use cria::ApiResponse;
use serde_json::Value;

pub(super) fn response_page_has_more(
    response: &ApiResponse,
    offset: usize,
    fetched: usize,
    limit: usize,
) -> bool {
    response
        .body
        .pointer("/data/more")
        .or_else(|| response.body.pointer("/more"))
        .and_then(Value::as_bool)
        .or_else(|| {
            response
                .body
                .pointer("/data/count")
                .or_else(|| response.body.pointer("/count"))
                .and_then(|value| parse_usize_value(Some(value)))
                .map(|count| offset.saturating_add(fetched) < count)
        })
        .unwrap_or(fetched >= limit)
}

pub(super) fn response_code(response: &ApiResponse) -> i64 {
    response.business_code().unwrap_or(response.status)
}

/// 喜欢歌曲和收藏页面共用同一写入结果；业务拒绝不能确认乐观状态。
pub(super) fn toggle_result(result: anyhow::Result<ApiResponse>) -> Result<(), String> {
    let response = result.map_err(|err| err.to_string())?;
    match response_code(&response) {
        200 => Ok(()),
        code => Err(code.to_string()),
    }
}

pub(super) fn response_message(response: &ApiResponse) -> String {
    first_non_empty(&response.body, &["/msg", "/message"])
        .unwrap_or_else(|| crate::status::localized("未知错误", "Unknown error").to_owned())
}

pub(super) fn parse_usize_value(value: Option<&Value>) -> Option<usize> {
    let value = value?;
    if let Some(number) = value.as_u64() {
        return Some(number as usize);
    }
    if let Some(number) = value.as_i64()
        && number >= 0
    {
        return Some(number as usize);
    }
    if let Some(text) = value.as_str() {
        return text.trim().parse::<usize>().ok();
    }
    None
}

pub(super) fn parse_value_as_string(value: Option<&Value>) -> Option<String> {
    let value = value?;
    if let Some(text) = value.as_str()
        && !text.trim().is_empty()
    {
        return Some(text.to_string());
    }
    if let Some(number) = value.as_i64() {
        return Some(number.to_string());
    }
    None
}

pub(super) fn first_non_empty(value: &Value, pointers: &[&str]) -> Option<String> {
    for pointer in pointers {
        if let Some(text) = value.pointer(pointer).and_then(|item| item.as_str()) {
            let text = text.trim();
            if !text.is_empty() {
                return Some(text.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests;
