//! Older thread frames still parse after the harness-switch additions.

use rein_protocol::{ClientRequest, Event, HarnessKind};

#[test]
fn an_older_turn_started_event_has_no_harness() {
    let event: Event = serde_json::from_value(serde_json::json!({
        "type": "turn_started",
        "thread_id": "th_1",
        "turn_id": "turn_1",
        "started_at": "2026-11-20T10:00:00Z",
    }))
    .expect("an older frame parses");
    match event {
        Event::TurnStarted { harness, .. } => assert_eq!(harness, None),
        other => panic!("wrong event: {other:?}"),
    }
}

#[test]
fn a_harness_switch_event_names_both_harnesses() {
    let event: Event = serde_json::from_value(serde_json::json!({
        "type": "harness_switched",
        "thread_id": "th_1",
        "from": "claude_code",
        "to": "codex",
    }))
    .expect("switch event parses");
    assert_eq!(
        event,
        Event::HarnessSwitched {
            thread_id: rein_protocol::ThreadId::new("th_1"),
            from: HarnessKind::ClaudeCode,
            to: HarnessKind::Codex,
        }
    );
}

#[test]
fn a_switch_request_without_an_agent_id_still_parses() {
    let request: ClientRequest = serde_json::from_value(serde_json::json!({
        "type": "switch_thread_harness",
        "thread_id": "th_1",
        "harness": "codex",
        "model": "gpt-5.1-codex",
    }))
    .expect("request parses");
    match request {
        ClientRequest::SwitchThreadHarness {
            harness, agent_id, ..
        } => {
            assert_eq!(harness, HarnessKind::Codex);
            assert_eq!(agent_id, None);
        }
        other => panic!("wrong request: {other:?}"),
    }
}

#[test]
fn lifecycle_v2_requests_parse_with_their_defaults() {
    let unsettle: ClientRequest = serde_json::from_value(serde_json::json!({
        "type": "unsettle_thread",
        "thread_id": "th_1",
    }))
    .expect("an unsettle without restore parses");
    assert_eq!(
        unsettle,
        ClientRequest::UnsettleThread {
            thread_id: rein_protocol::ThreadId::new("th_1"),
            restore: false,
            restore_unsettled_at: None,
            placement: None,
        }
    );
    let pin: ClientRequest = serde_json::from_value(serde_json::json!({
        "type": "pin_thread",
        "thread_id": "th_1",
    }))
    .expect("a pin without a key parses");
    assert!(matches!(
        pin,
        ClientRequest::PinThread {
            order_key: None,
            ..
        }
    ));
}

#[test]
fn a_drag_request_names_its_placement_and_an_older_one_still_parses() {
    let plain: ClientRequest = serde_json::from_value(serde_json::json!({
        "type": "unpin_thread",
        "thread_id": "th_1",
    }))
    .expect("an unpin without a placement parses");
    assert_eq!(
        plain,
        ClientRequest::UnpinThread {
            thread_id: rein_protocol::ThreadId::new("th_1"),
            placement: None,
        }
    );
    let wake: ClientRequest = serde_json::from_value(serde_json::json!({
        "type": "snooze",
        "thread_id": "th_1",
        "until": null,
        "placement": {
            "order_key": "c",
            "section_keys": [{ "thread_id": "th_2", "order_key": "f" }],
        },
    }))
    .expect("a wake with a placement parses");
    assert_eq!(
        wake,
        ClientRequest::Snooze {
            thread_id: rein_protocol::ThreadId::new("th_1"),
            until: None,
            placement: Some(rein_protocol::ActivePlacement {
                order_key: Some("c".into()),
                section_keys: Some(vec![rein_protocol::ThreadOrderKey {
                    thread_id: rein_protocol::ThreadId::new("th_2"),
                    order_key: "f".into(),
                }]),
            }),
        }
    );
    let reorder: ClientRequest = serde_json::from_value(serde_json::json!({
        "type": "reorder_active_thread",
        "thread_id": "th_1",
        "order_key": "m",
    }))
    .expect("a reorder without neighbours parses");
    assert!(matches!(
        reorder,
        ClientRequest::ReorderActiveThread {
            section_keys: None,
            ..
        }
    ));
    assert_eq!(rein_protocol::THREAD_LIFECYCLE, 6);
}

#[test]
fn lifecycle_settings_default_to_seven_days_and_null_means_never() {
    let empty: rein_protocol::ThreadLifecycleSettings =
        serde_json::from_value(serde_json::json!({})).unwrap();
    assert_eq!(
        empty,
        rein_protocol::ThreadLifecycleSettings {
            // Left out means "keep what is stored"; the daemon fills it in.
            snooze_presets: None,
            // The same for the Thread groups switch (ADR-145): a save from a
            // client that predates it never turns it off.
            thread_groups: None,
            thread_moves: None,
            suggest_next_prompt: None,
            keep_awake: None,
            max_active_subagents: None,
            ..Default::default()
        }
    );
    assert_eq!(empty.auto_settle_after_days, Some(7));
    assert!(empty.settle_on_merge);
    assert!(!empty.keep_pull_requests);
    // A save from before suggested prompts (ADR-143) leaves the switch out;
    // never stored still reads as on.
    assert!(empty.suggests_next_prompt());
    // The same for keeping the computer awake (ADR-262).
    assert!(empty.keeps_awake());
    // And for the subagent limit (ADR-273): never stored is no limit.
    assert_eq!(empty.active_subagent_limit(), None);

    let never: rein_protocol::ThreadLifecycleSettings =
        serde_json::from_value(serde_json::json!({ "auto_settle_after_days": null })).unwrap();
    assert_eq!(never.auto_settle_after_days, None);
    assert!(never.is_valid());
    for (days, valid) in [(0, false), (1, true), (90, true), (91, false)] {
        let settings = rein_protocol::ThreadLifecycleSettings {
            auto_settle_after_days: Some(days),
            ..Default::default()
        };
        assert_eq!(settings.is_valid(), valid, "{days}");
    }
}

#[test]
fn snooze_options_are_tagged_and_optional() {
    use rein_protocol::{SnoozePresetDay, SnoozePresetSetting, ThreadLifecycleSettings};
    // A settings body from before snooze options leaves the list out.
    let older: ThreadLifecycleSettings =
        serde_json::from_value(serde_json::json!({ "keep_pull_requests": true })).unwrap();
    assert_eq!(older.snooze_presets, None);
    assert_eq!(
        older.snooze_presets_or_default(),
        rein_protocol::default_snooze_presets()
    );
    // The default the daemon answers with carries T3's five options.
    let wire = serde_json::to_value(ThreadLifecycleSettings::default()).unwrap();
    assert_eq!(
        wire["snooze_presets"],
        serde_json::json!([
            { "kind": "after", "minutes": 60 },
            { "kind": "after", "minutes": 180 },
            { "kind": "at", "day": "today", "time": "18:00" },
            { "kind": "at", "day": "tomorrow", "time": "09:00" },
            { "kind": "at", "day": "monday", "time": "09:00" },
        ])
    );
    let parsed: SnoozePresetSetting = serde_json::from_value(
        serde_json::json!({ "kind": "at", "day": "saturday", "time": "21:30" }),
    )
    .unwrap();
    assert_eq!(
        parsed,
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Saturday,
            time: "21:30".into()
        }
    );
    assert!(parsed.is_valid());
}

#[test]
fn moving_a_thread_uses_a_registered_project_and_an_explicit_computer() {
    let request = serde_json::json!({
        "type":"move_thread_to_computer", "thread_id":"th_1",
        "computer":"studio", "project_id":"p1"
    });
    let parsed: ClientRequest = serde_json::from_value(request.clone()).unwrap();
    assert_eq!(serde_json::to_value(parsed).unwrap(), request);
}

#[test]
fn an_ungroup_distinguishes_an_absent_list_from_no_members() {
    for ids in [
        None,
        Some(vec![]),
        Some(vec![rein_protocol::ThreadId::new("th_1")]),
    ] {
        let mut wire = serde_json::json!({"type":"ungroup_threads","group_id":"group"});
        if let Some(ids) = &ids {
            wire["thread_ids"] = serde_json::json!(ids);
        }
        let request: ClientRequest = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&request).unwrap(), wire);
        assert!(
            matches!(request,ClientRequest::UngroupThreads{thread_ids,joined_before:None,..} if thread_ids == ids)
        );
    }
}
