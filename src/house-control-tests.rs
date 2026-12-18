use super::*;
use crate::house_control::{
    BridgeConfig, DEFAULT_COMPANION_APP_ID, LightControl, MAX_LIGHTS, MAX_PREVIEW_BYTES,
    MAX_PREVIEW_DIMENSION, PreviewImage, STALE_AFTER_SECS, Snapshot, Status, parse_helper_state,
    png_dimensions, write_preview_png,
};
use crate::model::{HomeWidget, WidgetPosition};
use crate::renderer::Draw;
use crate::state::Subpage;

fn ready_home_state() -> State {
    let mut state = super::ready();
    state
        .inventory
        .apps
        .push(App::new(DEFAULT_COMPANION_APP_ID, "House Control"));
    state.preferences.weather_location = Some(crate::weather::Location {
        name: "Testville".into(),
        region: String::new(),
        country: String::new(),
        latitude: 0.,
        longitude: 0.,
    });
    state.preferences.house_control.enabled = true;
    state.preferences.sanitize();
    state
}

fn minimal_valid_png(width: u32, height: u32) -> [u8; 33] {
    let mut bytes = [0u8; 33];
    bytes[0..8].copy_from_slice(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
    bytes[8..12].copy_from_slice(&13u32.to_be_bytes());
    bytes[12..16].copy_from_slice(b"IHDR");
    bytes[16..20].copy_from_slice(&width.to_be_bytes());
    bytes[20..24].copy_from_slice(&height.to_be_bytes());
    bytes[24] = 8;
    bytes[25] = 6;
    bytes
}

#[test]
fn house_control_widget_is_off_by_default_and_stores_no_credentials() {
    let mut preferences = Preferences::default();
    assert!(!preferences.has_widget(HomeWidget::HouseControl));
    assert_eq!(HomeWidget::HouseControl.span(), (2, 2));
    assert_eq!(
        HomeWidget::HouseControl.default_position(),
        WidgetPosition { column: 4, row: 1 }
    );
    assert!(preferences.can_place_widget(
        HomeWidget::HouseControl,
        HomeWidget::HouseControl.default_position()
    ));

    preferences.house_control.companion_app_id = "bad id with spaces".into();
    preferences.sanitize();
    assert_eq!(
        preferences.house_control.companion_app_id,
        DEFAULT_COMPANION_APP_ID
    );

    let serialized = serde_json::to_value(&preferences).unwrap();
    let object = serialized["house_control"].as_object().unwrap();
    let keys: Vec<&str> = object.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["companion_app_id", "enabled", "position"]);

    preferences.house_control.enabled = true;
    assert!(preferences.reset_widgets());
    assert!(!preferences.has_widget(HomeWidget::HouseControl));
}

#[test]
fn widget_grid_add_cancel_and_configure_preserve_back_navigation() {
    let mut state = ready_home_state();
    state.preferences.house_control.enabled = false;
    state.open(2);
    state.section = crate::state::WIDGETS_SECTION;
    state.overlay = Some(Overlay::WidgetCatalog {
        cell: HomeWidget::HouseControl.default_position().cell(),
        restore: Target::WidgetCell(HomeWidget::HouseControl.default_position().cell()),
    });
    state.focus = Target::AddWidget(HomeWidget::HouseControl);
    assert!(state.activate().is_empty());
    assert_eq!(
        state.subpage,
        Some(Subpage::WidgetPosition(HomeWidget::HouseControl))
    );

    // Back cancels placement without enabling the widget.
    assert!(state.back().is_empty());
    assert!(state.subpage.is_none());
    assert!(!state.preferences.has_widget(HomeWidget::HouseControl));

    // Confirm placement, then open Configure and verify Back returns to the grid cell.
    state.preferences.house_control.enabled = true;
    state.focus = Target::ConfigureWidget(HomeWidget::HouseControl);
    assert!(state.activate().is_empty());
    assert_eq!(state.subpage, Some(Subpage::HouseControl));
    assert_eq!(state.focus, Target::HouseControlOpenApp);
    assert_eq!(
        state.activate(),
        vec![Effect::Launch(DEFAULT_COMPANION_APP_ID.into())]
    );
    assert!(state.back().is_empty());
    assert!(state.subpage.is_none());
    assert_eq!(
        state.focus,
        Target::WidgetCell(HomeWidget::HouseControl.default_position().cell())
    );
}

#[test]
fn home_remote_focus_reaches_unconfigured_preview_and_launches_companion() {
    let mut state = ready_home_state();
    let rendered = super::scene(&state);
    assert!(
        rendered
            .controls
            .iter()
            .any(|control| control.target == Target::HouseControlPreview)
    );

    // Top bar Down reaches HouseControlPreview; OK launches the companion app.
    state.focus = Target::SettingsMenu;
    state.direction(Direction::Down, &rendered.controls);
    assert_eq!(state.focus, Target::HouseControlPreview);
    assert_eq!(
        state.activate(),
        vec![Effect::Launch(DEFAULT_COMPANION_APP_ID.into())]
    );

    // Down from unconfigured preview goes straight to the favorites dock,
    // and Up from the dock returns to the preview.
    state.direction(Direction::Down, &rendered.controls);
    assert!(matches!(state.focus, Target::App(_)));
    state.direction(Direction::Up, &rendered.controls);
    assert_eq!(state.focus, Target::HouseControlPreview);
}

#[test]
fn oversized_preview_and_stale_snapshots_are_bounded_and_preview_files_rotate() {
    let mut state = ready_home_state();
    state.house_control.set_status(Status::Ready(Snapshot {
        home_name: Some("  Living\nRoom  ".into()),
        lights_on: 9,
        lights_total: 4,
        updated_at_ms: None,
        preview: Some(PreviewImage {
            path: "/tmp/too-large.png".into(),
            width: MAX_PREVIEW_DIMENSION + 1,
            height: 256,
            byte_len: MAX_PREVIEW_BYTES + 1,
        }),
        lights: vec![],
        stale: true,
    }));

    let snapshot = state.house_control.snapshot().unwrap();
    assert_eq!(snapshot.home_name.as_deref(), Some("LivingRoom"));
    assert_eq!(snapshot.lights_on, 4);
    assert!(snapshot.preview.is_none());

    // Disappearing lights and disabled widget reconcile focus cleanly.
    state.focus = Target::HouseControlLight("pieza".into());
    state.reconcile_focus();
    assert_eq!(state.focus, Target::HouseControlPreview);

    state.preferences.house_control.enabled = false;
    state.reconcile_focus();
    assert!(matches!(state.focus, Target::App(_)));

    // PNG validation and private cache file rotation.
    let dir = std::env::temp_dir().join(format!(
        "luma-hc-preview-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let png1 = minimal_valid_png(192, 192);
    let png2 = minimal_valid_png(320, 320);
    assert_eq!(png_dimensions(&png1), Some((192, 192)));
    assert_eq!(
        png_dimensions(&minimal_valid_png(MAX_PREVIEW_DIMENSION + 1, 192)),
        None
    );
    let path1 = write_preview_png(&dir, 1000, &png1).expect("preview 1 written");
    assert!(std::path::Path::new(&path1).exists());
    let path2 = write_preview_png(&dir, 2000, &png2).expect("preview 2 written");
    assert_ne!(path1, path2);
    assert!(std::path::Path::new(&path2).exists());
    assert!(!std::path::Path::new(&path1).exists());

    // Helper parser rejects non-HA sources and marks old readings stale.
    let now_secs = 1_765_720_000i64;
    let demo_payload = json!({
        "source": "demo",
        "updatedAtMs": (now_secs - 5) * 1000,
        "lightsOn": 1,
        "lightsTotal": 2,
        "lights": []
    });
    assert!(parse_helper_state(&demo_payload, None, now_secs).is_none());

    let old_payload = json!({
        "source": "homeassistant",
        "updatedAtMs": (now_secs - STALE_AFTER_SECS - 30) * 1000,
        "homeName": "Mi casa",
        "lightsOn": 1,
        "lightsTotal": 4,
        "lights": []
    });
    let Status::Ready(old_snap) = parse_helper_state(&old_payload, None, now_secs).unwrap() else {
        panic!("expected Ready stale status");
    };
    assert!(old_snap.is_stale(now_secs));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn interactive_lights_navigation_pending_confirm_error_and_sane_back() {
    // BridgeConfig validates scheme + token length without touching Preferences.
    assert!(BridgeConfig::validated("ftp://192.168.0.10:8123", "abcdefghijklmnop").is_none());
    assert!(BridgeConfig::validated("http://192.168.0.10:8787", "short").is_none());
    assert!(BridgeConfig::validated("http://192.168.0.10:8787/", "abcdefghijklmnop1234").is_some());

    // parse_helper_state bounds light count and strips invalid IDs.
    let now_secs = 1_765_720_000i64;
    let payload = json!({
        "version": 1,
        "source": "homeassistant",
        "homeName": "Mi casa",
        "updatedAtMs": (now_secs - 3) * 1000,
        "lightsOn": 1,
        "lightsTotal": 3,
        "lights": [
            { "id": "pieza", "name": "Pieza", "on": false, "available": true },
            { "id": "../evil", "name": "Evil", "on": true, "available": true },
            { "id": "cocina", "name": "Cocina", "on": false, "available": true },
            { "id": "vestidor", "name": "Vestidor", "on": true, "available": false },
            { "id": "bano", "name": "Baño", "on": true, "available": true },
            { "id": "extra", "name": "Extra", "on": false, "available": true }
        ]
    });
    let Status::Ready(parsed) = parse_helper_state(
        &payload,
        PreviewImage::validated("/tmp/house-square.png", 320, 320, 14_000),
        now_secs,
    )
    .expect("valid helper state") else {
        panic!("expected Ready");
    };
    assert_eq!(parsed.lights.len(), MAX_LIGHTS);
    assert_eq!(
        parsed
            .lights
            .iter()
            .map(|l| l.id.as_str())
            .collect::<Vec<_>>(),
        vec!["pieza", "cocina", "vestidor", "bano"]
    );
    assert!(!parsed.lights[2].on && !parsed.lights[2].available);
    assert!(!parsed.is_stale(now_secs));
    assert!(parsed.is_stale(now_secs + STALE_AFTER_SECS));

    let mut state = ready_home_state();
    state.house_control.set_status(Status::Ready(parsed));

    let rendered = super::scene(&state);
    assert!(rendered.draw.iter().any(|draw| matches!(
        draw,
        Draw::Image(path, ..) | Draw::TintedImage(path, ..) if path == "/tmp/house-square.png"
    )));
    assert!(
        rendered
            .controls
            .iter()
            .any(|c| c.target == Target::HouseControlLight("pieza".into()))
    );

    // Up from dock lands directly on the first pinned light (not forcing companion launch).
    state.focus = state.first_content();
    state.direction(Direction::Up, &rendered.controls);
    assert_eq!(state.focus, Target::HouseControlLight("pieza".into()));

    // Down walks through lights; Left reaches preview; Right returns to lights.
    state.direction(Direction::Down, &rendered.controls);
    assert_eq!(state.focus, Target::HouseControlLight("cocina".into()));
    state.direction(Direction::Left, &rendered.controls);
    assert_eq!(state.focus, Target::HouseControlPreview);
    state.direction(Direction::Right, &rendered.controls);
    assert_eq!(state.focus, Target::HouseControlLight("pieza".into()));

    // OK on an interactive light queues explicit toggle WITHOUT launching companion app.
    assert!(state.activate().is_empty());
    assert!(state.house_control.is_light_pending("pieza"));
    // Duplicate OK while pending is ignored with notice.
    assert!(state.activate().is_empty());
    assert!(state.notice.is_some());

    // Applying authoritative confirmation clears pending and updates confirmed state.
    let mut confirmed_snap = state.house_control.snapshot().unwrap().clone();
    confirmed_snap.lights[0].on = true;
    confirmed_snap.lights_on = 2;
    assert!(
        state
            .house_control
            .apply_light_command_result("pieza", Ok(Status::Ready(confirmed_snap)))
    );
    assert!(!state.house_control.is_light_pending("pieza"));
    assert!(state.house_control.interactive_lights()[0].on);
    assert_eq!(state.house_control.snapshot().unwrap().lights_on, 2);

    // Applying a command failure clears pending, preserves confirmed state, and sets error.
    assert!(state.activate().is_empty());
    assert!(state.house_control.is_light_pending("pieza"));
    assert!(
        state
            .house_control
            .apply_light_command_result("pieza", Err("houseControlCommandFailed"))
    );
    assert!(!state.house_control.is_light_pending("pieza"));
    assert!(state.house_control.interactive_lights()[0].on);
    assert_eq!(
        state.house_control.last_error(),
        Some("houseControlCommandFailed")
    );

    // Offline light cannot be toggled and does not enter pending.
    state.focus = Target::HouseControlLight("vestidor".into());
    assert!(state.activate().is_empty());
    assert!(!state.house_control.is_light_pending("vestidor"));

    // Back from inside the widget returns focus cleanly to the Home dock and clears error.
    state.focus = Target::HouseControlLight("pieza".into());
    assert!(state.back().is_empty());
    assert!(matches!(state.focus, Target::App(_)));
    assert!(state.house_control.last_error().is_none());
    assert!(LightControl::sanitized("bad id", "X", true, true).is_none());
}

#[test]
fn widget_picker_gates_house_control_on_installed_app_inventory() {
    use crate::web_settings::WidgetChange;

    // 1. Uninstalled: absent from widget picker, AddWidget & web WidgetChange::Add refused.
    let mut state = super::ready();
    assert!(!state.house_control_installed());
    assert!(!state.preferences.has_widget(HomeWidget::HouseControl));
    assert_eq!(state.available_widget(HomeWidget::HouseControl), None);

    state.open(2);
    state.section = crate::state::WIDGETS_SECTION;
    state.overlay = Some(Overlay::WidgetCatalog {
        cell: HomeWidget::HouseControl.default_position().cell(),
        restore: Target::WidgetCell(HomeWidget::HouseControl.default_position().cell()),
    });
    let catalog_uninstalled = super::scene(&state);
    assert!(
        !catalog_uninstalled
            .controls
            .iter()
            .any(|c| c.target == Target::AddWidget(HomeWidget::HouseControl))
    );
    state.focus = Target::AddWidget(HomeWidget::HouseControl);
    assert!(state.activate().is_empty());
    assert!(state.subpage.is_none());
    assert!(
        state
            .apply_web_widget(WidgetChange::Add {
                widget: HomeWidget::HouseControl,
                column: 4,
                row: 1,
            })
            .is_empty()
    );
    assert!(!state.preferences.has_widget(HomeWidget::HouseControl));

    // 2. Installed: never auto-placed, appears in widget picker, and unconfigured opens setup only on select.
    state
        .inventory
        .apps
        .push(App::new(DEFAULT_COMPANION_APP_ID, "House Control"));
    assert!(state.house_control_installed());
    assert!(!state.preferences.has_widget(HomeWidget::HouseControl));
    assert_eq!(
        state.available_widget(HomeWidget::HouseControl),
        Some(HomeWidget::HouseControl)
    );
    let catalog_installed = super::scene(&state);
    assert!(
        catalog_installed
            .controls
            .iter()
            .any(|c| c.target == Target::AddWidget(HomeWidget::HouseControl))
    );

    // Place via picker, return Home: unconfigured widget stays quiet until explicitly selected.
    state.focus = Target::AddWidget(HomeWidget::HouseControl);
    assert!(state.activate().is_empty());
    assert_eq!(
        state.subpage,
        Some(Subpage::WidgetPosition(HomeWidget::HouseControl))
    );
    assert_eq!(state.activate(), vec![Effect::Save]);
    assert!(state.preferences.has_widget(HomeWidget::HouseControl));
    state.open(0);
    assert!(matches!(
        state.house_control.status(),
        Status::Unavailable { .. }
    ));
    state.focus = Target::HouseControlPreview;
    assert_eq!(
        state.activate(),
        vec![Effect::Launch(DEFAULT_COMPANION_APP_ID.into())]
    );

    // 3. Uninstalled while saved: hidden from picker again WITHOUT deleting saved user prefs,
    //    and selecting preview degrades gracefully without launching missing app.
    let saved_prefs = state.preferences.house_control.clone();
    state
        .inventory
        .apps
        .retain(|app| app.id != DEFAULT_COMPANION_APP_ID);
    assert!(!state.house_control_installed());
    assert_eq!(state.available_widget(HomeWidget::HouseControl), None);
    assert_eq!(state.preferences.house_control, saved_prefs);
    state.focus = Target::HouseControlPreview;
    assert!(state.activate().is_empty());
    assert!(state.notice.is_some());

    // Open catalog while uninstalled (even if widget removed from Home): still hidden, focus reconciles cleanly.
    state.preferences.house_control.enabled = false;
    state.open(2);
    state.section = crate::state::WIDGETS_SECTION;
    state.overlay = Some(Overlay::WidgetCatalog {
        cell: 0,
        restore: Target::WidgetCell(0),
    });
    state.focus = Target::AddWidget(HomeWidget::HouseControl);
    state.reconcile_focus();
    assert_ne!(state.focus, Target::AddWidget(HomeWidget::HouseControl));
}
