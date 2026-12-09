use lc_backend::{Event, Request, Response, WireError};
use lc_service::{ServiceError, ServiceEvent};
use serde_json::{Value, json};

#[test]
fn protocol_lines_match_python_backend_bytes() {
    let request = Request::parse(
        r#"{"id":["会话",true,{"value":123456789012345678901234567890}],"method":"snapshot"}"#
            .as_bytes(),
    )
    .unwrap();
    assert!(request.params.is_empty());
    let event = Event::from(ServiceEvent {
        sequence: 1,
        session_id: None,
        name: "progress".into(),
        payload: json!({"stage": "stream_setup", "state": "completed", "seconds": 1.0}),
    });
    let actual = [
        event.encode_line().unwrap(),
        Response {
            id: request.id,
            outcome: Ok(Value::Null),
        }
        .encode_line()
        .unwrap(),
        Response::invalid_request().encode_line().unwrap(),
        Response {
            id: Value::Null,
            outcome: Ok(json!({"closed": true})),
        }
        .encode_line()
        .unwrap(),
    ]
    .concat();
    assert_eq!(actual.as_bytes(), include_bytes!("fixtures/protocol.jsonl"));
}

#[test]
fn request_validation_keeps_opaque_ids_and_rejects_non_object_params() {
    for input in [
        "null",
        "[]",
        "{",
        r#"{"method":"snapshot"}"#,
        r#"{"id":1,"method":null}"#,
        r#"{"id":1,"method":"snapshot","params":null}"#,
        r#"{"id":1,"method":"snapshot","params":[]}"#,
    ] {
        assert_eq!(
            Request::parse(input.as_bytes()).err(),
            Some(WireError::invalid_request())
        );
    }
    for id in [
        "null",
        "false",
        "1",
        "1.0",
        "\"id\"",
        "[]",
        "{}",
        r#"{"$serde_json::private::Number": "kept", "decimal": 1.234567890123456789}"#,
    ] {
        let request = Request::parse(
            format!(r#"{{"id":{id},"method":"snapshot","params":{{}}}}"#).as_bytes(),
        )
        .unwrap();
        let response = Response {
            id: request.id,
            outcome: Ok(Value::Null),
        }
        .encode_line()
        .unwrap();
        assert_eq!(
            response,
            format!("{{\"type\": \"response\", \"id\": {id}, \"result\": null}}\n")
        );
    }
}

#[test]
fn service_error_keeps_code_and_serializes_only_redacted_message() {
    let error = WireError::from_service(
        ServiceError::new("capture_failed", "错误：sample"),
        |message| message.replace("sample", "[redacted]"),
    );
    let response = Response {
        id: json!(12),
        outcome: Err(error),
    }
    .encode_line()
    .unwrap();
    assert_eq!(
        response,
        "{\"type\": \"response\", \"id\": 12, \"error\": {\"code\": \"capture_failed\", \"message\": \"错误：[redacted]\"}}\n"
    );
}
