use prism::mcp::{handle, native_thread, operation, serve, tools};
use serde_json::{Value, json};
use std::io::Cursor;
use uuid::Uuid;

#[test]
fn oversized_line_is_drained_before_next_request() {
    for newline in [true, false] {
        let mut input = vec![b'x'; prism::model::MAX_PAYLOAD_BYTES * 2];
        if newline {
            input.extend_from_slice(b"\n{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}\n");
        }
        let mut output = Vec::new();
        serve(Cursor::new(input), &mut output).unwrap();
        let replies: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(replies[0]["error"].is_object());
        assert_eq!(replies.len(), if newline { 2 } else { 1 });
        if newline {
            assert_eq!(replies[1]["id"], 3);
        }
    }
}

#[test]
fn native_identity_rejects_malformed_nested_metadata() {
    let thread = Uuid::new_v4().to_string();
    for nested in [
        json!({"thread_id": 123}),
        json!("invalid"),
        json!({"thread_id": Uuid::new_v4()}),
    ] {
        assert!(
            native_thread(
                &json!({"params":{"_meta":{"threadId":thread,"x-codex-turn-metadata":nested}}})
            )
            .is_err()
        );
    }
}

#[test]
fn native_identity_uses_only_canonical_metadata() {
    let thread = Uuid::new_v4().to_string();
    assert_eq!(native_thread(&json!({"params":{"_meta":{"threadId":thread,"x-codex-turn-metadata":{"thread_id":thread}}}})).unwrap(), thread);
    assert!(native_thread(&json!({"params":{"arguments":{"threadId":thread}}})).is_err());
    assert!(native_thread(&json!({"params":{"_meta":{"threadId":Uuid::nil()}}})).is_err());
    assert!(operation("prism_inspect", json!({"thread_id":thread})).is_err());
}

#[test]
fn invalid_json_rpc_envelope_is_rejected() {
    for request in [
        json!({"id":1,"method":"ping"}),
        json!({"jsonrpc":"2.0","id":{},"method":"ping"}),
        json!([]),
    ] {
        assert_eq!(handle(&request).unwrap()["error"]["code"], -32600);
    }
}

#[test]
fn protocol_negotiation_and_notifications_are_compatible() {
    for version in ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"] {
        let response = handle(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":version}})).unwrap();
        assert_eq!(response["result"]["protocolVersion"], version);
    }
    assert!(handle(&json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
    assert_eq!(tools()["tools"].as_array().unwrap().len(), 8);
    for name in ["prism_inspect", "prism_questions", "prism_status"] {
        assert!(operation(name, json!({})).is_ok());
    }
}

#[test]
fn status_uses_the_bridge_operation_without_arguments() {
    let tools = tools();
    let status = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "prism_status")
        .unwrap();
    assert_eq!(status["inputSchema"]["properties"], json!({}));
    assert_eq!(status["inputSchema"]["additionalProperties"], false);
    for arguments in [json!({}), Value::Null] {
        assert!(matches!(
            operation("prism_status", arguments).unwrap(),
            prism::bridge::Operation::Status(_)
        ));
    }
    for arguments in [
        json!({"thread_id": Uuid::new_v4()}),
        json!({"binding": "/tmp/binding.json"}),
        json!({"unexpected": true}),
        json!([]),
    ] {
        assert!(operation("prism_status", arguments).is_err());
    }
}

#[test]
fn patch_takes_the_revision_and_partial_elements_without_identity_arguments() {
    let tools = tools();
    let patch = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "prism_patch")
        .unwrap();
    let schema = &patch["inputSchema"];
    assert_eq!(
        schema["required"],
        json!(["document_id", "expected_revision", "elements"])
    );
    assert_eq!(schema["additionalProperties"], false);
    let elements = &schema["properties"]["elements"];
    assert_eq!(
        (&elements["minItems"], &elements["maxItems"]),
        (&json!(1), &json!(2000))
    );
    assert_eq!(elements["items"]["required"], json!(["id"]));
    assert_eq!(elements["items"]["additionalProperties"], false);

    let document = Uuid::new_v4();
    let element = Uuid::new_v4();
    let arguments = |elements: Value| json!({"document_id": document, "expected_revision": 3, "elements": elements});
    let prism::bridge::Operation::Patch(request) = operation(
        "prism_patch",
        arguments(
            json!([{"id": element, "title": "Renamed"}, {"id": Uuid::new_v4(), "source": null}]),
        ),
    )
    .unwrap() else {
        panic!("prism_patch is the patch operation");
    };
    assert_eq!(
        (request.document_id, request.expected_revision),
        (document, 3)
    );
    assert_eq!(request.elements[0].title.as_deref(), Some("Renamed"));
    assert_eq!(request.elements[0].source, None);
    assert_eq!(request.elements[1].source, Some(None));

    let valid = json!([{"id": element, "title": "Renamed"}]);
    for (key, value) in [
        ("thread_id", json!(Uuid::new_v4())),
        ("binding", json!("/tmp/binding.json")),
        ("request_id", json!(Uuid::new_v4())),
        ("title", json!("Document title")),
        ("relationships", json!([])),
    ] {
        let mut arguments = arguments(valid.clone());
        arguments[key] = value;
        assert!(operation("prism_patch", arguments).is_err(), "{key}");
    }
    for elements in [
        json!([{"id": element, "title": "Renamed", "archived": true}]),
        json!([{"id": element, "title": null}]),
        json!([{"title": "No ID"}]),
        json!({"id": element, "title": "Not a list"}),
    ] {
        assert!(
            operation("prism_patch", arguments(elements.clone())).is_err(),
            "{elements}"
        );
    }
    for arguments in [
        json!({"document_id": document, "elements": valid}),
        json!({"document_id": null, "expected_revision": 3, "elements": valid}),
        json!({"document_id": document, "expected_revision": null, "elements": valid}),
        json!({"document_id": document, "expected_revision": -1, "elements": valid}),
        json!({"document_id": document, "expected_revision": 3}),
        json!({}),
    ] {
        assert!(
            operation("prism_patch", arguments.clone()).is_err(),
            "{arguments}"
        );
    }
}

#[test]
fn inspect_takes_the_read_options_without_identity_arguments() {
    use prism::bridge::{InspectOnly, Operation};
    let tools = tools();
    let inspect = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "prism_inspect")
        .unwrap();
    let schema = &inspect["inputSchema"];
    assert_eq!(schema["required"], json!([]));
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["outline"], json!({"type": "boolean"}));
    assert_eq!(
        schema["properties"]["only"]["anyOf"],
        json!([{"enum": ["groups"]}, {"type": "null"}])
    );
    let ids = &schema["properties"]["ids"]["anyOf"][0];
    assert_eq!(
        (&ids["minItems"], &ids["maxItems"], &ids["uniqueItems"]),
        (&json!(1), &json!(prism::model::MAX_SELECTION), &json!(true))
    );

    let document = Uuid::new_v4();
    let record = Uuid::new_v4();
    let params = |arguments: Value| {
        let Operation::Inspect(params) = operation("prism_inspect", arguments).unwrap() else {
            panic!("prism_inspect is the inspect operation");
        };
        params
    };
    let given = params(
        json!({"document_id": document, "outline": true, "only": "groups", "ids": [record]}),
    );
    assert_eq!(
        (given.document_id, given.cursor, given.outline),
        (Some(document), None, true)
    );
    assert_eq!(
        (given.only, given.ids),
        (Some(InspectOnly::Groups), Some(vec![record]))
    );
    // Omitted and null both mean not given.
    for arguments in [
        json!({"document_id": document}),
        json!({"document_id": document, "outline": false, "only": null, "ids": null}),
    ] {
        let plain = params(arguments);
        assert_eq!((plain.outline, plain.only, plain.ids), (false, None, None));
    }

    for (key, value) in [
        ("thread_id", json!(Uuid::new_v4())),
        ("binding", json!("/tmp/binding.json")),
        ("expected_revision", json!(1)),
        ("unexpected", json!(true)),
        ("outline", json!(null)),
        ("outline", json!("true")),
        ("only", json!("elements")),
        ("only", json!(["groups"])),
        ("ids", json!(record)),
        ("ids", json!(["not-a-uuid"])),
    ] {
        let mut arguments = json!({"document_id": document});
        arguments[key] = value.clone();
        assert!(
            operation("prism_inspect", arguments).is_err(),
            "{key}: {value}"
        );
    }
}

#[test]
fn reorder_takes_the_revision_and_element_ids_without_identity_arguments() {
    let tools = tools();
    let reorder = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "prism_reorder")
        .unwrap();
    let schema = &reorder["inputSchema"];
    assert_eq!(
        schema["required"],
        json!(["document_id", "expected_revision", "ids"])
    );
    assert_eq!(schema["additionalProperties"], false);
    let ids = &schema["properties"]["ids"];
    assert_eq!(
        (&ids["minItems"], &ids["maxItems"], &ids["uniqueItems"]),
        (&json!(2), &json!(2000), &json!(true))
    );

    let document = Uuid::new_v4();
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    let arguments =
        |ids: Value| json!({"document_id": document, "expected_revision": 3, "ids": ids});
    let prism::bridge::Operation::Reorder(request) =
        operation("prism_reorder", arguments(json!([second, first]))).unwrap()
    else {
        panic!("prism_reorder is the reorder operation");
    };
    assert_eq!(
        (request.document_id, request.expected_revision),
        (document, 3)
    );
    assert_eq!(request.ids, vec![second, first]);

    let valid = json!([second, first]);
    for (key, value) in [
        ("thread_id", json!(Uuid::new_v4())),
        ("binding", json!("/tmp/binding.json")),
        ("request_id", json!(Uuid::new_v4())),
        ("elements", json!([])),
        ("relationships", json!([])),
    ] {
        let mut arguments = arguments(valid.clone());
        arguments[key] = value;
        assert!(operation("prism_reorder", arguments).is_err(), "{key}");
    }
    for ids in [
        json!([{"id": first}, {"id": second}]),
        json!([first, "not an ID"]),
        json!([first, null]),
        json!(first),
    ] {
        assert!(
            operation("prism_reorder", arguments(ids.clone())).is_err(),
            "{ids}"
        );
    }
    for arguments in [
        json!({"document_id": document, "ids": valid}),
        json!({"document_id": null, "expected_revision": 3, "ids": valid}),
        json!({"document_id": document, "expected_revision": null, "ids": valid}),
        json!({"document_id": document, "expected_revision": -1, "ids": valid}),
        json!({"document_id": document, "expected_revision": 3}),
        json!({}),
    ] {
        assert!(
            operation("prism_reorder", arguments.clone()).is_err(),
            "{arguments}"
        );
    }
}

#[test]
fn missing_native_thread_cannot_attach() {
    for name in ["prism_inspect", "prism_status"] {
        let result = handle(&json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":{}}})).unwrap();
        assert_eq!(result["result"]["isError"], true);
        assert!(
            result["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("native caller metadata is missing")
        );
    }
}

#[test]
fn stdio_recovers_from_bad_json_without_replying_to_notifications() {
    let input = b"invalid\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}\n";
    let mut output = Vec::new();
    serve(Cursor::new(input), &mut output).unwrap();
    let replies: Vec<Value> = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["error"]["code"], -32700);
    assert_eq!(replies[1]["result"], json!({}));
}
