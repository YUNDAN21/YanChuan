use lc_backend::Request;
use lc_backend::params::{optional_param, read_param, required_param};
use lc_service::ServiceError;
use serde_json::Value;

#[test]
fn required_lookup_distinguishes_missing_keys_from_null() {
    let request =
        Request::parse(br#"{"id":4,"method":"chat.send","params":{"question":null}}"#).unwrap();
    assert_eq!(
        required_param(&request.params, "question"),
        Ok(&Value::Null)
    );
    for key in ["meeting_id", "connection"] {
        assert_eq!(
            required_param(&request.params, key),
            Err(ServiceError::request_failed(format!("'{key}'")))
        );
    }
}

#[test]
fn required_keys_can_be_extracted_before_type_checks() {
    let request =
        Request::parse(br#"{"id":4,"method":"schedule.set","params":{"minutes":true}}"#).unwrap();
    let result = (|| {
        let minutes = required_param(&request.params, "minutes")?;
        required_param(&request.params, "automatic")?;
        read_param(minutes, Value::as_i64, "总结间隔须为整数分钟")
    })();
    assert_eq!(result, Err(ServiceError::request_failed("'automatic'")));
}

#[test]
fn readers_preserve_contract_messages_and_json_types() {
    let request = Request::parse(
        br#"{"id":4,"method":"test","params":{"true":true,"float":1.5,"int":10,"text":"yes","null":null}}"#,
    )
    .unwrap();
    let params = &request.params;
    for key in ["true", "float", "text", "null"] {
        let message = "录音保留数量须为 1–999 的整数";
        assert_eq!(
            optional_param(params, key, Value::as_i64, message),
            Err(ServiceError::request_failed(message))
        );
    }
    assert_eq!(
        optional_param(params, "int", Value::as_i64, "整数"),
        Ok(Some(10))
    );
    assert_eq!(
        optional_param(params, "missing", Value::as_i64, "整数"),
        Ok(None)
    );
    assert_eq!(
        read_param(
            required_param(params, "text").unwrap(),
            Value::as_bool,
            "关闭后保留在托盘须为布尔值"
        ),
        Err(ServiceError::request_failed("关闭后保留在托盘须为布尔值"))
    );
    assert_eq!(
        optional_param(params, "null", |v| v.is_null().then_some(()), "null"),
        Ok(Some(()))
    );
}
