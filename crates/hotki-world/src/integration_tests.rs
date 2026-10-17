//! Integration coverage for test-world event delivery.

use std::time::Duration;

use crate::{FocusChange, FocusSnapshot, TestWorld, WindowKey, WorldEvent, WorldView};

#[tokio::test]
async fn testworld_snapshot_and_focus() {
    let world = TestWorld::new();
    let focus = FocusSnapshot {
        app: "TestApp".into(),
        title: "TestTitle".into(),
        pid: 42,
        id: 7,
        display_id: None,
    };
    let mut cursor = world.subscribe();
    world.set_focus(Some(focus.clone()));

    let snap = world.snapshot();
    assert_eq!(snap.focused, Some(focus));

    let status = world.status();
    assert_eq!(status.windows_count, 1);
    assert_eq!(status.focused, Some(WindowKey { pid: 42, id: 7 }));

    let deadline = tokio::time::Instant::now() + Duration::from_millis(50);
    let event = world.next_event_until(&mut cursor, deadline).await;
    assert!(
        matches!(
            event,
            Some(WorldEvent::FocusChanged(FocusChange::Focused(
                hotki_protocol::FocusSnapshot { pid: 42, .. }
            )))
        ),
        "focus change event should be observed"
    );
}

#[tokio::test]
async fn same_window_title_change_emits_focus_event() {
    let world = TestWorld::new();
    let mut cursor = world.subscribe();
    let focus = |title: &str| FocusSnapshot {
        app: "TestApp".into(),
        title: title.into(),
        pid: 42,
        id: 7,
        display_id: Some(1),
    };

    world.set_focus(Some(focus("First")));
    let deadline = tokio::time::Instant::now() + Duration::from_millis(50);
    world.next_event_until(&mut cursor, deadline).await;

    world.set_focus(Some(focus("Second")));
    let deadline = tokio::time::Instant::now() + Duration::from_millis(50);
    let event = world.next_event_until(&mut cursor, deadline).await;

    assert!(matches!(
        event,
        Some(WorldEvent::FocusChanged(FocusChange::Focused(
            hotki_protocol::FocusSnapshot { id: 7, title, .. }
        ))) if title == "Second"
    ));
    assert_eq!(
        world.snapshot().focused.map(|focus| focus.title),
        Some("Second".into())
    );
}

#[tokio::test]
async fn clearing_focus_emits_an_explicit_clear() {
    let world = TestWorld::new();
    let focus = FocusSnapshot {
        app: "TestApp".into(),
        title: "TestTitle".into(),
        pid: 42,
        id: 7,
        display_id: None,
    };
    world.set_focus(Some(focus));
    let mut cursor = world.subscribe();

    world.set_focus(None);

    let status = world.status();
    assert_eq!(status.windows_count, 0);
    assert_eq!(status.focused, None);

    let deadline = tokio::time::Instant::now() + Duration::from_millis(50);
    assert_eq!(
        world.next_event_until(&mut cursor, deadline).await,
        Some(WorldEvent::FocusChanged(FocusChange::Cleared))
    );
}
