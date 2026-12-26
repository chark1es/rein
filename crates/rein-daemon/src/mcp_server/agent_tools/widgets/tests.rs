//! The widget tools over a real manager, approval gate and store.

use std::time::Duration;

use rein_mcp::sharing::ConfirmationGate;
use rein_protocol::{ApprovalDecision, McpShareApproval};

use super::super::environment::tests::Setup;
use super::*;

async fn setup() -> Setup {
    let mut setup = Setup::new(None).await;
    setup.provider.home_widgets = Some(Arc::new(HomeWidgetStore::open(setup.dir.path())));
    setup
        .provider
        .settings
        .set_capability(rein_protocol::mcp::AgentCapability::HomeWidgets, true)
        .expect("enable phone widgets");
    setup
}

fn store(setup: &Setup) -> &Arc<HomeWidgetStore> {
    setup.provider.home_widgets.as_ref().expect("store")
}

async fn call(setup: &Setup, name: &str, args: Value) -> Result<Value, ToolError> {
    setup
        .provider
        .call_widgets(&setup.scope, name, &args)
        .await
        .map(|result| result.structured_content.expect("structured"))
}

async fn answered(
    setup: &Setup,
    name: &str,
    args: Value,
    decision: ApprovalDecision,
) -> (Result<Value, ToolError>, McpShareApproval) {
    tokio::join!(call(setup, name, args), async {
        let card = setup.card().await;
        assert!(setup.gate.respond(&card.approval_id, decision));
        card
    })
}

fn release() -> Value {
    json!({
        "title": "Release",
        "value": "7 of 9",
        "progress": 78,
        "rows": [{"label": "Blocked", "value": "1"}]
    })
}

#[test]
fn every_name_has_one_definition_and_only_the_list_reads() {
    let tools = definitions();
    let defined: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(defined, NAMES);
    for tool in &tools {
        assert_eq!(tool.input_schema["additionalProperties"], false);
        let hint = tool
            .annotations
            .as_ref()
            .and_then(|annotations| annotations.read_only_hint);
        assert_eq!(hint == Some(true), tool.name == "phone_widgets_list");
    }
}

#[tokio::test]
async fn a_widget_is_made_only_after_the_person_saw_all_of_it() {
    let setup = setup().await;
    let (result, card) = answered(
        &setup,
        "phone_widget_create",
        release(),
        ApprovalDecision::Deny,
    )
    .await;
    assert!(result.unwrap_err().message.contains("did not approve"));
    assert!(store(&setup).view().widgets.is_empty());
    for text in ["Release", "7 of 9", "78%", "Blocked: 1"] {
        assert!(card.arguments_preview.contains(text), "{text}");
    }

    let (result, _) = answered(
        &setup,
        "phone_widget_create",
        release(),
        ApprovalDecision::Approve,
    )
    .await;
    let made = result.expect("made")["widget"].clone();
    assert_eq!(made["kept_by_this_thread"], true);
    assert_eq!(made["thread_id"], setup.caller.as_str());

    let listed = call(&setup, "phone_widgets_list", json!({}))
        .await
        .expect("list");
    assert_eq!(listed["widgets"], json!([made]));
    setup.stop().await;
}

#[tokio::test]
async fn the_thread_that_keeps_a_widget_changes_and_removes_it_without_a_card() {
    let setup = setup().await;
    let (result, _) = answered(
        &setup,
        "phone_widget_create",
        release(),
        ApprovalDecision::Approve,
    )
    .await;
    let id = result.expect("made")["widget"]["id"].clone();

    // Only what is named changes, and null clears.
    let changed = call(
        &setup,
        "phone_widget_update",
        json!({"widget_id": id, "value": "8 of 9", "progress": null}),
    )
    .await
    .expect("update")["widget"]
        .clone();
    assert_eq!(changed["title"], "Release");
    assert_eq!(changed["value"], "8 of 9");
    assert_eq!(changed["progress"], Value::Null);
    assert_eq!(changed["rows"][0]["label"], "Blocked");

    // Nothing may be left with only a title.
    assert!(
        call(
            &setup,
            "phone_widget_update",
            json!({"widget_id": id, "value": null, "rows": []}),
        )
        .await
        .is_err()
    );
    call(&setup, "phone_widget_remove", json!({"widget_id": id}))
        .await
        .expect("remove");
    assert!(store(&setup).view().widgets.is_empty());
    assert!(setup.gate.pending().is_empty());
    setup.stop().await;
}

#[tokio::test]
async fn another_threads_widget_waits_for_the_person_and_then_changes_hands() {
    let setup = setup().await;
    let other = store(&setup)
        .create(
            ThreadId::new("th_other"),
            HomeWidgetContent {
                title: "Nightly".into(),
                value: Some("Green".into()),
                ..HomeWidgetContent::default()
            },
        )
        .expect("create");
    let change = json!({"widget_id": other.id, "value": "Red"});

    let (denied, card) = answered(
        &setup,
        "phone_widget_update",
        change.clone(),
        ApprovalDecision::Deny,
    )
    .await;
    assert!(denied.is_err());
    assert!(card.arguments_preview.contains("Nightly"));
    let (denied, _) = answered(
        &setup,
        "phone_widget_remove",
        json!({"widget_id": other.id}),
        ApprovalDecision::Deny,
    )
    .await;
    assert!(denied.is_err());
    assert_eq!(store(&setup).view().widgets, [other]);

    let (changed, _) = answered(
        &setup,
        "phone_widget_update",
        change,
        ApprovalDecision::Approve,
    )
    .await;
    assert_eq!(
        changed.expect("changed")["widget"]["kept_by_this_thread"],
        true
    );
    setup.stop().await;
}

#[tokio::test]
async fn a_change_made_while_the_person_decides_is_not_overwritten() {
    let setup = setup().await;
    let keeper = ThreadId::new("th_other");
    let content = |value: &str| HomeWidgetContent {
        title: "Nightly".into(),
        value: Some(value.into()),
        ..HomeWidgetContent::default()
    };
    let read = store(&setup)
        .create(keeper.clone(), content("Green"))
        .expect("create");
    let (result, ()) = tokio::join!(
        call(
            &setup,
            "phone_widget_update",
            json!({"widget_id": read.id, "value": "Red"})
        ),
        async {
            let card = setup.card().await;
            store(&setup)
                .update(&read, keeper.clone(), content("Amber"))
                .expect("the keeper's change");
            assert!(
                setup
                    .gate
                    .respond(&card.approval_id, ApprovalDecision::Approve)
            );
        }
    );
    assert!(result.unwrap_err().message.contains("meanwhile"));
    assert_eq!(
        store(&setup).view().widgets[0].value.as_deref(),
        Some("Amber")
    );
    setup.stop().await;
}

#[tokio::test]
async fn links_actions_secrets_and_hidden_text_have_no_way_in() {
    let setup = setup().await;
    for extra in ["url", "script", "action", "image", "thread_id"] {
        let mut args = release();
        args[extra] = json!("x");
        assert!(
            call(&setup, "phone_widget_create", args).await.is_err(),
            "{extra}"
        );
    }
    let secret = format!("ghp_{}", "a1B2c3D4e5F6".repeat(3));
    for value in [secret.as_str(), "7\u{202E}of 9", "two\nlines"] {
        let mut args = release();
        args["value"] = json!(value);
        assert!(
            call(&setup, "phone_widget_create", args).await.is_err(),
            "{value:?}"
        );
    }
    assert!(setup.gate.pending().is_empty(), "the person was not asked");
    setup.stop().await;
}

/// The card refuses what it cannot show whole, so the longest widget has to
/// fit on it.
#[tokio::test]
async fn the_longest_widget_fits_on_the_card() {
    let setup = setup().await;
    let line = |count: usize| "x".repeat(count);
    let args = json!({
        "title": line(HOME_WIDGET_TITLE_CHARS),
        "value": line(HOME_WIDGET_VALUE_CHARS),
        "detail": line(HOME_WIDGET_DETAIL_CHARS),
        "progress": 100,
        "rows": vec![
            json!({"label": line(HOME_WIDGET_ROW_CHARS), "value": line(HOME_WIDGET_ROW_CHARS)});
            HOME_WIDGET_ROWS_MAX
        ]
    });
    let (result, _) = tokio::time::timeout(
        Duration::from_secs(20),
        answered(
            &setup,
            "phone_widget_create",
            args,
            ApprovalDecision::Approve,
        ),
    )
    .await
    .expect("a card was shown");
    result.expect("made");
    setup.stop().await;
}

#[tokio::test]
async fn turning_the_switch_off_while_the_card_waits_changes_nothing() {
    let setup = setup().await;
    let (result, ()) = tokio::join!(call(&setup, "phone_widget_create", release()), async {
        let card = setup.card().await;
        setup
            .provider
            .settings
            .set_capability(rein_protocol::mcp::AgentCapability::HomeWidgets, false)
            .expect("turn off");
        assert!(
            setup
                .gate
                .respond(&card.approval_id, ApprovalDecision::Approve)
        );
    });
    assert!(result.is_err());
    assert!(store(&setup).view().widgets.is_empty());
    setup.stop().await;
}
