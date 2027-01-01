use super::*;

#[test]
fn event_and_action_fields_are_separate() -> Result<()> {
    let catalog = catalog()?;
    let send = catalog.get("thread_send").unwrap();
    assert_eq!(send.action, Some(Action::ThreadSend));
    assert!(send.inputs["to"].required);
    assert_eq!(send.inputs["reply_to"].schema["minimum"], 1);
    assert!(
        send.field(Stage::Before, Source::Receipt, "delivery")
            .is_none()
    );
    let delivery = send
        .field(Stage::After, Source::Receipt, "delivery")
        .unwrap();
    assert!(delivery.matches(&json!("queued"), Operator::Equals, &json!("queued"))?);
    for invalid in [Value::Null, json!("observed"), json!(1)] {
        assert!(!delivery.matches(&invalid, Operator::NotEquals, &json!("queued"))?);
    }
    assert!(
        delivery
            .matches(&json!("queued"), Operator::Equals, &json!("seen"))
            .is_err()
    );
    assert!(send.inputs["message"].operators().is_empty());
    assert!(send.inputs["message"].reference(&json!("secret")).is_none());
    assert!(catalog.get("bash").unwrap().action.is_none());
    assert!(catalog.get("codemode").is_none());
    assert!(catalog.get("t3_thread_send").is_none());
    Ok(())
}

#[test]
fn notification_is_action_only_with_one_fixed_recipient() -> Result<()> {
    let tools = catalog()?;
    let notify = &tools["notify_local"];
    assert_eq!(notify.action, Some(Action::NotifyLocal));
    assert_eq!(notify.label, local_notification().label);
    assert!(notify.triggers.is_empty());
    assert!(notify.fields(Stage::After, Source::Receipt).is_none());
    assert_eq!(notify.inputs.len(), 1);
    let recipient = &notify.inputs["recipient"];
    assert!(recipient.required);
    assert!(recipient.reference(&json!("local")).is_some());
    assert!(recipient.reference(&json!("other")).is_none());
    assert_eq!(notify.parameters["additionalProperties"], false);
    assert!(
        notify.receipts["state"]
            .reference(&json!("delivered"))
            .is_some()
    );
    assert!(
        notify.receipts["state"]
            .reference(&json!("success"))
            .is_none()
    );
    assert!(notify.receipts["state"].matches(
        &json!("cancelled"),
        Operator::Equals,
        &json!("cancelled")
    )?);
    assert_eq!(local_notification().script_sha256.len(), 64);
    assert_eq!(tools.values().filter(|t| t.action.is_some()).count(), 2);
    Ok(())
}

#[test]
fn invalid_metadata_cannot_expand_access() {
    let yaml = include_str!("../../../assets/tool-semantics.yaml");
    for (from, to) in [
        ("action: thread_send", "action: bash"),
        ("action: thread_send", "action: notify_local"),
        ("action: notify_local", "action: thread_send"),
        ("id: notify_local", "id: notify_local\n  triggers: [before]"),
        ("id: bash", "id: bash\n  action: thread_send"),
        ("id: read", "id: read\n  permission: shell"),
        ("id: find", "id: grep"),
        ("id: write", "id: extension"),
        ("[path, 写入路径, path]", "[path, 写入路径, number]"),
        (
            "[delivery, 受理方式, delivery]",
            "[token, 受理方式, identifier]",
        ),
        ("[answers, 答复, private]", "[answers, 答复, identifier]"),
    ] {
        let modified = yaml.replacen(from, to, 1);
        assert_ne!(modified, yaml);
        assert!(
            load::parse(&modified).is_err(),
            "Unexpectedly accepted {to}"
        );
    }
}

#[test]
fn matcher_keys_round_trip_without_exposing_private_inputs() -> Result<()> {
    let tools = catalog()?;
    for name in crate::pi::NATIVE_TOOLS
        .into_iter()
        .filter(|s| *s != "codemode")
    {
        assert_eq!(tools[name].source, Provider::Pi);
        assert!(tools[name].action.is_none());
    }
    let write = &tools["write"];
    for (key, value) in [
        ("input.path", json!("src/lib.rs")),
        ("outcome.status", json!("succeeded")),
        ("context.role", json!("review")),
    ] {
        let (prefix, key) = key.split_once('.').unwrap();
        let source: Source = serde_json::from_value(json!(prefix))?;
        let field = write.field(Stage::After, source, key).unwrap();
        assert!(field.matches(&value, Operator::Equals, &value)?);
        assert_eq!(json!(source), prefix);
    }
    assert!(
        write
            .field(Stage::Before, Source::Outcome, "status")
            .is_none()
    );
    assert!(
        write.inputs["content"]
            .reference(&json!("secret"))
            .is_none()
    );
    assert!(
        write.inputs["path"]
            .reference(&json!("Authorization: Bearer secret"))
            .is_none()
    );
    assert!(
        tools["delegate_task"].receipts["status"]
            .reference(&json!("started"))
            .is_none()
    );
    assert!(
        tools["thread_list"].inputs["limit"]
            .reference(&json!(101))
            .is_none()
    );
    assert!(
        tools["thread_send"].receipts["message_id"]
            .reference(&json!(0))
            .is_none()
    );
    Ok(())
}

#[test]
fn task_and_thread_receipts_are_typed_and_available_only_after_execution() -> Result<()> {
    let tools = catalog()?;
    let status = &tools["task_status"];
    let running = json!("running");
    let working = json!("working");
    let summary = &status.receipts["status"];
    let detail = &status.receipts["work_state"];
    assert!(summary.reference(&running).is_some());
    assert!(summary.reference(&working).is_none());
    assert!(detail.reference(&working).is_some());
    assert!(detail.reference(&running).is_none());
    for tool in tools.values().filter(|tool| !tool.triggers.is_empty()) {
        for source in [Source::Outcome, Source::Receipt] {
            assert!(tool.fields(Stage::Before, source).is_none());
            assert!(tool.fields(Stage::After, source).is_some());
        }
    }
    for key in ["run_id", "call_id", "parent_call_id"] {
        let id = status.field(Stage::Before, Source::Context, key).unwrap();
        assert!(id.reference(&json!(1)).is_none());
    }
    let read = &tools["thread_read"];
    assert_eq!(read.receipts["view"].schema, read.inputs["view"].schema);
    assert!(read.receipts["total"].reference(&json!(0)).is_some());
    assert!(read.receipts["offset"].reference(&json!(-1)).is_none());
    assert!(read.receipts["version"].reference(&json!(1)).is_some());
    assert!(
        tools["request_decision"].receipts["request_id"]
            .reference(&json!(1))
            .is_none()
    );
    Ok(())
}

#[test]
fn mixed_identifiers_compare_without_coercing_numeric_text() -> Result<()> {
    let read = &catalog()?["thread_read"];
    for field in [
        &read.inputs["message_id"],
        &read.inputs["version"],
        &read.receipts["version"],
    ] {
        let text = json!("123");
        let integer = field.integer_alternative("123").unwrap();
        assert_eq!(integer, json!(123));
        assert!(field.matches(&text, Operator::Equals, &text)?);
        assert!(field.matches(&integer, Operator::Equals, &integer)?);
        assert!(!field.matches(&text, Operator::Equals, &integer)?);
        assert!(!field.matches(&integer, Operator::Equals, &text)?);
        for id in ["00123", "1.2", "1e3", "brief:123", "18446744073709551616"] {
            assert!(field.integer_alternative(id).is_none());
            assert!(field.reference(&json!(id)).is_some());
        }
    }
    assert!(
        read.inputs["thread_id"]
            .integer_alternative("123")
            .is_none()
    );
    Ok(())
}

#[test]
fn workflow_schemas_match_the_runtime() -> Result<()> {
    let snapshot = crate::workflow::builtin(crate::store::TaskMode::Development)?;
    let task = serde_json::from_value(
        json!({"id":"fixture","spec":{},"source":"fixture","revision":1,"generation":1,"phase":"test","ready_at":0,"created_at":0,"data":{"agent_workflow_digest":snapshot["digest"],"agent_workflow":snapshot}}),
    )?;
    let schemas = super::super::tools::schemas(&task);
    assert!(!schemas.is_empty());
    for schema in schemas {
        let tool = catalog()?.get(schema["name"].as_str().unwrap()).unwrap();
        assert_eq!(tool.parameters, schema["parameters"]);
    }
    Ok(())
}
