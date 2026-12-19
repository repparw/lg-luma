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
#[test]
fn service_tick_refresh_toggle_and_unavailable_bridge_against_mock_helper() {
    use crate::house_control::{BRIDGE_CONFIG_FILENAME, HouseControl, Service};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn read_request(stream: &mut TcpStream) -> String {
        let mut bytes = Vec::new();
        let mut buf = [0u8; 2048];
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    bytes.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&bytes).to_string();
                    if let Some(header_end) = text.find("\r\n\r\n") {
                        let content_length = text
                            .split("\r\n")
                            .find_map(|line| {
                                line.strip_prefix("content-length:")
                                    .or_else(|| line.strip_prefix("Content-Length:"))?
                                    .trim()
                                    .parse::<usize>()
                                    .ok()
                            })
                            .unwrap_or(0);
                        if bytes.len() >= header_end + 4 + content_length {
                            break;
                        }
                    }
                }
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&bytes).to_string()
    }

    fn write_config(dir: &Path, endpoint: &str) {
        std::fs::write(
            dir.join(BRIDGE_CONFIG_FILENAME),
            format!(
                "{{\"endpoint\":\"{endpoint}\",\"bearer_token\":\"test-bearer-token-0123456789\"}}"
            ),
        )
        .unwrap();
    }

    fn state_body(light_on: bool, lights_on: u16) -> String {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        json!({
            "version": 1,
            "source": "homeassistant",
            "homeName": "Mi casa",
            "updatedAtMs": now_ms,
            "lights": [
                { "id": "pieza", "name": "Pieza", "on": light_on, "available": true }
            ],
            "lightsOn": lights_on,
            "lightsTotal": 1,
            "hasPreview": false,
            "scenes": []
        })
        .to_string()
    }

    let dir = std::env::temp_dir().join(format!(
        "luma-hc-service-test-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let accept_listener = listener.try_clone().unwrap();
    let hits_server = hits.clone();
    let requests_server = requests.clone();
    std::thread::spawn(move || {
        for stream in accept_listener.incoming() {
            let Ok(mut stream) = stream else {
                break;
            };
            let request = read_request(&mut stream);
            let count = hits_server.fetch_add(1, Ordering::SeqCst);
            requests_server.lock().unwrap().push(request.clone());
            let (code, reason, body) = if count == 0 {
                (
                    503,
                    "Service Unavailable",
                    "{\"error\":\"backend_unavailable\"}".to_string(),
                )
            } else if request.starts_with("POST /v1/lights/pieza") {
                (200, "OK", state_body(true, 1))
            } else {
                (200, "OK", state_body(false, 0))
            };
            let response = format!(
                "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });

    write_config(&dir, &format!("http://127.0.0.1:{port}"));
    let mut preferences = Preferences::default();
    preferences.house_control.enabled = true;
    preferences.sanitize();
    assert!(preferences.has_widget(HomeWidget::HouseControl));

    let service = Service::new(dir.clone(), true);
    let mut house = HouseControl::default();
    let mut now = 1_800_000_000i64;
    let tick = |house: &mut HouseControl, now: &mut i64| {
        *now += 1;
        house.tick(&service, &preferences, crate::state::Page::Home, true, *now);
    };

    // Phase A: first refresh hits a 503 from the helper -> Unavailable.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut unavailable_seen = false;
    while Instant::now() < deadline {
        tick(&mut house, &mut now);
        if hits.load(Ordering::SeqCst) >= 1 && matches!(house.status(), Status::Unavailable { .. })
        {
            unavailable_seen = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(unavailable_seen, "expected Unavailable after a 503 helper");

    // The doubled backoff suppresses further requests until it elapses.
    for _ in 0..5 {
        tick(&mut house, &mut now);
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "no re-request before the backoff elapses"
    );

    // Phase B: a later refresh succeeds and lands a sanitized snapshot.
    now += 10_000;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && house.snapshot().is_none() {
        tick(&mut house, &mut now);
        std::thread::sleep(Duration::from_millis(5));
    }
    let snapshot = house.snapshot().expect("expected Ready after a 200 helper");
    assert_eq!(snapshot.home_name.as_deref(), Some("Mi casa"));
    assert_eq!(snapshot.lights.len(), 1);
    assert_eq!(snapshot.lights[0].id, "pieza");
    assert!(!snapshot.lights[0].on && snapshot.lights[0].available);
    assert!(house.last_error().is_none());

    // Phase C: a helper that stopped accepting connections degrades to
    // Unavailable without touching the mock again.
    let before = hits.load(Ordering::SeqCst);
    write_config(&dir, "http://127.0.0.1:1");
    now += 10_000;
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut dead_seen = false;
    while Instant::now() < deadline {
        tick(&mut house, &mut now);
        if matches!(
            house.status(),
            Status::Unavailable {
                reason_key: "houseControlUnavailable"
            }
        ) {
            dead_seen = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(dead_seen, "expected Unavailable after the helper died");
    assert_eq!(hits.load(Ordering::SeqCst), before);

    // Phase D: restoring the helper and toggling a light performs exactly one
    // explicit on/off POST and applies the authoritative confirmation.
    write_config(&dir, &format!("http://127.0.0.1:{port}"));
    now += 10_000;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && house.snapshot().is_none() {
        tick(&mut house, &mut now);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(house.snapshot().is_some(), "expected Ready after restoring");
    assert_eq!(house.queue_light_toggle("pieza"), Ok(true));
    assert!(house.is_light_pending("pieza"));
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && house.is_light_pending("pieza") {
        tick(&mut house, &mut now);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!house.is_light_pending("pieza"), "toggle never confirmed");
    let snapshot = house.snapshot().unwrap();
    assert!(snapshot.lights[0].on);
    assert_eq!(snapshot.lights_on, 1);
    assert!(house.last_error().is_none());

    let logged = requests.lock().unwrap();
    let gets = logged
        .iter()
        .filter(|request| request.starts_with("GET /v1/state"))
        .count();
    assert!(gets >= 2, "expected repeated state refreshes, got {gets}");
    let posts = logged
        .iter()
        .filter(|request| request.starts_with("POST /v1/lights/pieza"))
        .count();
    assert_eq!(posts, 1, "toggle must be a single explicit POST");
    let post = logged
        .iter()
        .find(|request| request.starts_with("POST /v1/lights/pieza"))
        .unwrap();
    let post_lower = post.to_ascii_lowercase();
    assert!(
        post_lower.contains("authorization: bearer test-bearer-token-0123456789"),
        "POST missing the widget bearer header: {post}"
    );
    assert!(post.contains("\"on\":true"));
    for request in logged.iter() {
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer"),
            "request missing the widget bearer header: {request}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stale_ready_snapshots_from_refresh_and_light_command_do_not_roll_back_state() {
    use crate::house_control::{BRIDGE_CONFIG_FILENAME, HouseControl, Service};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn read_request(stream: &mut TcpStream) -> String {
        let mut bytes = Vec::new();
        let mut buf = [0u8; 2048];
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    bytes.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&bytes).to_string();
                    if let Some(header_end) = text.find("\r\n\r\n") {
                        let content_length = text
                            .split("\r\n")
                            .find_map(|line| {
                                line.strip_prefix("content-length:")
                                    .or_else(|| line.strip_prefix("Content-Length:"))?
                                    .trim()
                                    .parse::<usize>()
                                    .ok()
                            })
                            .unwrap_or(0);
                        if bytes.len() >= header_end + 4 + content_length {
                            break;
                        }
                    }
                }
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&bytes).to_string()
    }

    fn write_config(dir: &Path, endpoint: &str) {
        std::fs::write(
            dir.join(BRIDGE_CONFIG_FILENAME),
            format!(
                "{{\"endpoint\":\"{endpoint}\",\"bearer_token\":\"test-bearer-token-0123456789\"}}"
            ),
        )
        .unwrap();
    }

    fn state_body_at(light_on: bool, lights_on: u16, updated_at_ms: i64) -> String {
        json!({
            "version": 1,
            "source": "homeassistant",
            "homeName": "Mi casa",
            "updatedAtMs": updated_at_ms,
            "lights": [
                { "id": "pieza", "name": "Pieza", "on": light_on, "available": true }
            ],
            "lightsOn": lights_on,
            "lightsTotal": 1,
            "hasPreview": false,
            "scenes": []
        })
        .to_string()
    }

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let older_ts = now_ms - 2_000;
    let newer_ts = now_ms - 1_000;

    let mut preferences = Preferences::default();
    preferences.house_control.enabled = true;
    preferences.sanitize();
    assert!(preferences.has_widget(HomeWidget::HouseControl));

    // Scenario 1: an older GET /v1/state snapshot arriving after a newer
    // POST /v1/lights/pieza confirmation must not roll back pieza.
    {
        let dir = std::env::temp_dir().join(format!(
            "luma-hc-monotonic-refresh-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let get_hits = Arc::new(AtomicUsize::new(0));
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        let accept_listener = listener.try_clone().unwrap();
        let get_hits_server = get_hits.clone();
        let requests_server = requests.clone();
        std::thread::spawn(move || {
            for stream in accept_listener.incoming() {
                let Ok(mut stream) = stream else {
                    break;
                };
                let request = read_request(&mut stream);
                requests_server.lock().unwrap().push(request.clone());
                let body = if request.starts_with("POST /v1/lights/pieza") {
                    state_body_at(true, 1, newer_ts)
                } else {
                    let count = get_hits_server.fetch_add(1, Ordering::SeqCst);
                    if count == 0 {
                        // Initial snapshot at older_ts (off).
                        state_body_at(false, 0, older_ts)
                    } else {
                        // Stale refresh at older_ts (off) arriving after the newer POST.
                        state_body_at(false, 0, older_ts)
                    }
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });

        write_config(&dir, &format!("http://127.0.0.1:{port}"));
        let service = Service::new(dir.clone(), true);
        let mut house = HouseControl::default();
        let mut now = 1_800_000_000i64;
        let tick = |house: &mut HouseControl, now: &mut i64| {
            *now += 1;
            house.tick(&service, &preferences, crate::state::Page::Home, true, *now)
        };

        // Initial GET /v1/state lands pieza OFF at older_ts.
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && house.snapshot().is_none() {
            tick(&mut house, &mut now);
            std::thread::sleep(Duration::from_millis(5));
        }
        let initial = house.snapshot().expect("expected initial Ready snapshot");
        assert!(!initial.lights[0].on);
        assert_eq!(initial.updated_at_ms, Some(older_ts));

        // Toggle pieza -> POST /v1/lights/pieza confirms ON at newer_ts.
        assert_eq!(house.queue_light_toggle("pieza"), Ok(true));
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && house.is_light_pending("pieza") {
            tick(&mut house, &mut now);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!house.is_light_pending("pieza"));
        let confirmed = house.snapshot().unwrap();
        assert!(confirmed.lights[0].on);
        assert_eq!(confirmed.lights_on, 1);
        assert_eq!(confirmed.updated_at_ms, Some(newer_ts));

        // Trigger a subsequent GET /v1/state that returns the stale older_ts snapshot.
        now += 10_000;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && get_hits.load(Ordering::SeqCst) < 2 {
            tick(&mut house, &mut now);
            std::thread::sleep(Duration::from_millis(5));
        }
        // Drain the stale refresh response.
        for _ in 0..5 {
            tick(&mut house, &mut now);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(get_hits.load(Ordering::SeqCst) >= 2);
        let after_stale_refresh = house.snapshot().unwrap();
        assert!(
            after_stale_refresh.lights[0].on,
            "stale GET /v1/state must not roll back pieza from on to off"
        );
        assert_eq!(after_stale_refresh.lights_on, 1);
        assert_eq!(after_stale_refresh.updated_at_ms, Some(newer_ts));
        assert!(house.last_error().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    // Scenario 2: an older POST /v1/lights/pieza confirmation arriving after a
    // newer Status::Ready snapshot must keep the newer state, clear pending, and
    // reset backoff_secs.
    {
        let dir = std::env::temp_dir().join(format!(
            "luma-hc-monotonic-post-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let post_hits = Arc::new(AtomicUsize::new(0));

        let accept_listener = listener.try_clone().unwrap();
        let hits_server = hits.clone();
        let post_hits_server = post_hits.clone();
        std::thread::spawn(move || {
            for stream in accept_listener.incoming() {
                let Ok(mut stream) = stream else {
                    break;
                };
                let request = read_request(&mut stream);
                let count = hits_server.fetch_add(1, Ordering::SeqCst);
                let (code, reason, body) = if count == 0 {
                    // First refresh fails with 503 so backoff_secs doubles above 5s.
                    (
                        503,
                        "Service Unavailable",
                        "{\"error\":\"backend_unavailable\"}".to_string(),
                    )
                } else if request.starts_with("POST /v1/lights/pieza") {
                    post_hits_server.fetch_add(1, Ordering::SeqCst);
                    // Stale confirmation predating newer_ts with pieza still off.
                    (200, "OK", state_body_at(false, 0, older_ts))
                } else {
                    (200, "OK", state_body_at(true, 1, newer_ts))
                };
                let response = format!(
                    "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });

        write_config(&dir, &format!("http://127.0.0.1:{port}"));
        let service = Service::new(dir.clone(), true);
        let mut house = HouseControl::default();
        let mut now = 1_800_000_000i64;
        let tick = |house: &mut HouseControl, now: &mut i64| {
            *now += 1;
            house.tick(&service, &preferences, crate::state::Page::Home, true, *now)
        };

        // Hit the 503 first so backoff_secs doubles to 10.
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && house.backoff_secs() == 5 {
            tick(&mut house, &mut now);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(house.backoff_secs(), 10);

        // Install a newer Ready snapshot at newer_ts (pieza ON) while backoff is elevated.
        let Status::Ready(newer_snapshot) = parse_helper_state(
            &serde_json::from_str(&state_body_at(true, 1, newer_ts)).unwrap(),
            None,
            now_ms / 1000,
        )
        .unwrap() else {
            panic!("expected Ready snapshot");
        };
        house.set_status(Status::Ready(newer_snapshot));
        assert_eq!(house.backoff_secs(), 10);

        // Queue a toggle on pieza; the mock responds with an older snapshot at older_ts.
        assert_eq!(house.queue_light_toggle("pieza"), Ok(false));
        assert!(house.is_light_pending("pieza"));

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && house.is_light_pending("pieza") {
            tick(&mut house, &mut now);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(post_hits.load(Ordering::SeqCst), 1);
        assert!(
            !house.is_light_pending("pieza"),
            "stale POST confirmation must still clear pending state"
        );
        assert_eq!(
            house.backoff_secs(),
            5,
            "stale POST confirmation must still reset backoff_secs"
        );
        let current = house.snapshot().unwrap().clone();
        assert!(
            current.lights[0].on,
            "stale POST confirmation must not overwrite newer Ready snapshot"
        );
        assert_eq!(current.lights_on, 1);
        assert_eq!(current.updated_at_ms, Some(newer_ts));

        // Verify timestamp edge cases directly on apply_light_command_result:
        // - None timestamp is rejected when current has Some(ts)
        let mut no_ts = current.clone();
        no_ts.updated_at_ms = None;
        no_ts.lights[0].on = false;
        no_ts.lights_on = 0;
        assert!(!house.apply_light_command_result("pieza", Ok(Status::Ready(no_ts))));
        assert!(house.snapshot().unwrap().lights[0].on);
        assert_eq!(house.snapshot().unwrap().updated_at_ms, Some(newer_ts));

        // - Equal timestamp with identical state avoids redundant redraws
        assert!(!house.apply_light_command_result("pieza", Ok(Status::Ready(current.clone()))));

        // - Equal timestamp with updated state is accepted
        let mut same_ts_update = current.clone();
        same_ts_update.lights[0].on = false;
        same_ts_update.lights_on = 0;
        assert!(house.apply_light_command_result("pieza", Ok(Status::Ready(same_ts_update))));
        assert!(!house.snapshot().unwrap().lights[0].on);
        assert_eq!(house.snapshot().unwrap().updated_at_ms, Some(newer_ts));

        // - Reconnect from Unavailable accepts any valid Ready snapshot
        house.set_status(Status::default());
        assert!(house.snapshot().is_none());
        let mut reconnect_snap = current.clone();
        reconnect_snap.updated_at_ms = Some(older_ts);
        assert!(house.apply_light_command_result("pieza", Ok(Status::Ready(reconnect_snap))));
        assert_eq!(house.snapshot().unwrap().updated_at_ms, Some(older_ts));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

mod convergence_harness {
    use super::*;
    use crate::house_control::{BRIDGE_CONFIG_FILENAME, HouseControl, Service};
    use std::collections::VecDeque;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    pub const TEST_BEARER: &str = "test-bearer-token-0123456789";

    #[derive(Clone, Debug)]
    pub struct RecordedRequest {
        pub method: String,
        pub path: String,
        pub authorization: Option<String>,
        pub body: String,
    }

    pub struct HeldGate {
        arrived: mpsc::Receiver<RecordedRequest>,
        release: mpsc::Sender<()>,
    }

    impl HeldGate {
        pub fn wait_arrived(&self) -> RecordedRequest {
            self.arrived
                .recv_timeout(Duration::from_secs(3))
                .expect("timed out waiting for mock bridge request")
        }

        pub fn release(self) {
            let _ = self.release.send(());
        }
    }

    enum ScriptAction {
        Reply {
            status: u16,
            reason: &'static str,
            body: String,
        },
        Hold {
            arrived: mpsc::Sender<RecordedRequest>,
            release: mpsc::Receiver<()>,
            status: u16,
            reason: &'static str,
            body: String,
        },
        DropConnection,
    }

    pub struct MockBridge {
        addr: SocketAddr,
        script: Arc<Mutex<VecDeque<ScriptAction>>>,
        requests: Arc<Mutex<Vec<RecordedRequest>>>,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl MockBridge {
        pub fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let script: Arc<Mutex<VecDeque<ScriptAction>>> = Arc::new(Mutex::new(VecDeque::new()));
            let requests: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));

            let script_bg = script.clone();
            let requests_bg = requests.clone();
            let stop_bg = stop.clone();
            let handle = std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop_bg.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(mut stream) = stream else {
                        break;
                    };
                    let Some(recorded) = parse_request(&mut stream) else {
                        continue;
                    };
                    requests_bg.lock().unwrap().push(recorded.clone());
                    let action =
                        script_bg
                            .lock()
                            .unwrap()
                            .pop_front()
                            .unwrap_or(ScriptAction::Reply {
                                status: 503,
                                reason: "Service Unavailable",
                                body: "{\"error\":\"unscripted\"}".to_string(),
                            });
                    match action {
                        ScriptAction::Reply {
                            status,
                            reason,
                            body,
                        } => write_http_response(&mut stream, status, reason, &body),
                        ScriptAction::Hold {
                            arrived,
                            release,
                            status,
                            reason,
                            body,
                        } => {
                            let _ = arrived.send(recorded);
                            let _ = release.recv_timeout(Duration::from_secs(3));
                            write_http_response(&mut stream, status, reason, &body);
                        }
                        ScriptAction::DropConnection => {
                            drop(stream);
                        }
                    }
                }
            });

            Self {
                addr,
                script,
                requests,
                stop,
                handle: Some(handle),
            }
        }

        pub fn endpoint(&self) -> String {
            format!("http://{}", self.addr)
        }

        pub fn push_reply(&self, status: u16, reason: &'static str, body: impl Into<String>) {
            self.script.lock().unwrap().push_back(ScriptAction::Reply {
                status,
                reason,
                body: body.into(),
            });
        }

        pub fn push_hold(
            &self,
            status: u16,
            reason: &'static str,
            body: impl Into<String>,
        ) -> HeldGate {
            let (arrived_tx, arrived_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            self.script.lock().unwrap().push_back(ScriptAction::Hold {
                arrived: arrived_tx,
                release: release_rx,
                status,
                reason,
                body: body.into(),
            });
            HeldGate {
                arrived: arrived_rx,
                release: release_tx,
            }
        }

        pub fn push_drop(&self) {
            self.script
                .lock()
                .unwrap()
                .push_back(ScriptAction::DropConnection);
        }

        pub fn requests(&self) -> Vec<RecordedRequest> {
            self.requests.lock().unwrap().clone()
        }

        pub fn request_count(&self) -> usize {
            self.requests.lock().unwrap().len()
        }

        pub fn assert_all_authorized(&self) {
            let expected = format!("Bearer {TEST_BEARER}");
            for req in self.requests() {
                assert_eq!(
                    req.authorization.as_deref(),
                    Some(expected.as_str()),
                    "missing/invalid bearer auth on {} {}",
                    req.method,
                    req.path
                );
            }
        }
    }

    impl Drop for MockBridge {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(self.addr);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    pub struct TempBridgeDir {
        path: PathBuf,
    }

    impl TempBridgeDir {
        pub fn new(label: &str, endpoint: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "luma-hc-{label}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&path).unwrap();
            let dir = Self { path };
            dir.write_endpoint(endpoint);
            dir
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn write_endpoint(&self, endpoint: &str) {
            std::fs::write(
                self.path.join(BRIDGE_CONFIG_FILENAME),
                format!("{{\"endpoint\":\"{endpoint}\",\"bearer_token\":\"{TEST_BEARER}\"}}"),
            )
            .unwrap();
        }
    }

    impl Drop for TempBridgeDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    pub fn enabled_preferences() -> Preferences {
        let mut preferences = Preferences::default();
        preferences.house_control.enabled = true;
        preferences.sanitize();
        preferences
    }

    pub fn fresh_base_ms() -> i64 {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        now_ms - 10_000
    }

    pub fn state_json(updated_at_ms: i64, lights: &[(&str, &str, bool, bool)]) -> String {
        let lights_on = lights.iter().filter(|l| l.2 && l.3).count();
        let items: Vec<_> = lights
            .iter()
            .map(|(id, name, on, available)| {
                json!({ "id": id, "name": name, "on": on, "available": available })
            })
            .collect();
        json!({
            "version": 1,
            "source": "homeassistant",
            "homeName": "Mi casa",
            "updatedAtMs": updated_at_ms,
            "lights": items,
            "lightsOn": lights_on,
            "lightsTotal": lights.len(),
            "hasPreview": false,
            "scenes": []
        })
        .to_string()
    }

    pub fn poll_until(
        house: &mut HouseControl,
        service: &Service,
        preferences: &Preferences,
        now: i64,
        condition: impl Fn(&HouseControl) -> bool,
        context: &str,
    ) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            house.tick(service, preferences, crate::state::Page::Home, true, now);
            if condition(house) {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("timed out waiting for condition: {context}");
    }

    fn parse_request(stream: &mut TcpStream) -> Option<RecordedRequest> {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let mut bytes = Vec::new();
        let mut buf = [0u8; 2048];
        let mut header_end = None;
        let mut content_length = 0usize;
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    bytes.extend_from_slice(&buf[..n]);
                    if header_end.is_none()
                        && let Some(pos) = bytes.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos);
                        let headers = String::from_utf8_lossy(&bytes[..pos]);
                        content_length = headers
                            .split("\r\n")
                            .skip(1)
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                    }
                    if let Some(end) = header_end
                        && bytes.len() >= end + 4 + content_length
                    {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let end = header_end?;
        let head = String::from_utf8_lossy(&bytes[..end]);
        let mut lines = head.split("\r\n");
        let mut req_line = lines.next()?.split_whitespace();
        let method = req_line.next()?.to_owned();
        let path = req_line.next()?.to_owned();
        let authorization = lines.find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("authorization")
                .then(|| value.trim().to_owned())
        });
        let body_start = end + 4;
        let body_end = (body_start + content_length).min(bytes.len());
        let body = String::from_utf8_lossy(&bytes[body_start..body_end]).into_owned();
        Some(RecordedRequest {
            method,
            path,
            authorization,
            body,
        })
    }

    fn write_http_response(stream: &mut TcpStream, status: u16, reason: &str, body: &str) {
        let response = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    }
}

#[test]
fn delayed_bridge_reply_enforces_doubled_backoff_and_rejects_stale_response() {
    use crate::house_control::{HouseControl, Service};
    use convergence_harness::{
        MockBridge, TempBridgeDir, enabled_preferences, fresh_base_ms, poll_until, state_json,
    };

    let bridge = MockBridge::start();
    let dir = TempBridgeDir::new("delayed", &bridge.endpoint());
    let preferences = enabled_preferences();
    let service = Service::new(dir.path().to_path_buf(), true);
    let mut house = HouseControl::default();
    let mut now = 1_800_000_000i64;
    let base_ms = fresh_base_ms();

    // 1. Establish initial Ready state so transitioning to Unavailable proves the delayed 503 landed.
    bridge.push_reply(
        200,
        "OK",
        state_json(base_ms, &[("pieza", "Pieza", false, true)]),
    );
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| h.snapshot().is_some(),
        "initial Ready before delayed 503",
    );
    assert_eq!(bridge.request_count(), 1);

    // 2. Hold next GET /v1/state past the 5s backoff window, then reply 503.
    let delayed_503 = bridge.push_hold(
        503,
        "Service Unavailable",
        "{\"error\":\"backend_unavailable\"}",
    );
    now += 6;
    house.tick(&service, &preferences, crate::state::Page::Home, true, now);
    let req2 = delayed_503.wait_arrived();
    assert_eq!(req2.method, "GET");
    assert_eq!(req2.path, "/v1/state");

    // Advance past the 5s poll window while still in flight: no duplicate request.
    now += 20;
    for _ in 0..3 {
        now += 1;
        house.tick(&service, &preferences, crate::state::Page::Home, true, now);
    }
    assert_eq!(bridge.request_count(), 2);

    // Release delayed 503 and verify doubled 10s backoff is enforced from arrival time.
    delayed_503.release();
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| matches!(h.status(), Status::Unavailable { .. }) && h.pending_light_count() == 0,
        "delayed 503 applied",
    );
    for _ in 0..9 {
        now += 1;
        house.tick(&service, &preferences, crate::state::Page::Home, true, now);
    }
    assert_eq!(
        bridge.request_count(),
        2,
        "delayed 503 must enforce doubled 10s backoff before retrying"
    );

    // 3. Once backoff elapses, a fresh snapshot lands (pieza ON at base_ms + 2000).
    let ts_new = base_ms + 2_000;
    bridge.push_reply(
        200,
        "OK",
        state_json(ts_new, &[("pieza", "Pieza", true, true)]),
    );
    now += 2;
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| h.snapshot().is_some(),
        "fresh Ready after backoff",
    );
    assert_eq!(bridge.request_count(), 3);
    assert!(house.snapshot().unwrap().lights[0].on);
    assert_eq!(house.snapshot().unwrap().lights_on, 1);

    // 4. A subsequent delayed GET returns an older snapshot (pieza OFF at base_ms + 1000).
    let ts_old = base_ms + 1_000;
    let stale_gate = bridge.push_hold(
        200,
        "OK",
        state_json(ts_old, &[("pieza", "Pieza", false, true)]),
    );
    now += 6;
    house.tick(&service, &preferences, crate::state::Page::Home, true, now);
    let req4 = stale_gate.wait_arrived();
    assert_eq!(req4.path, "/v1/state");
    stale_gate.release();

    // Trigger a follow-up request once the stale reply has been drained to prove it was processed.
    let probe_gate = bridge.push_hold(
        200,
        "OK",
        state_json(ts_new, &[("pieza", "Pieza", true, true)]),
    );
    let probe_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < probe_deadline && bridge.request_count() < 5 {
        now += 6;
        house.tick(&service, &preferences, crate::state::Page::Home, true, now);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(
        bridge.request_count() >= 5,
        "follow-up refresh confirms stale reply was drained"
    );
    let _ = probe_gate.wait_arrived();
    probe_gate.release();
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| h.snapshot().and_then(|s| s.updated_at_ms) == Some(ts_new),
        "probe drained",
    );

    let snap = house.snapshot().unwrap();
    assert!(snap.lights[0].on, "stale delayed reply rolled back light");
    assert_eq!(snap.lights_on, 1);
    assert_eq!(snap.updated_at_ms, Some(ts_new));
    assert_eq!(house.pending_light_count(), 0);
    assert!(house.last_error().is_none());
    bridge.assert_all_authorized();
}

#[test]
fn out_of_order_snapshot_and_toggle_confirmations_never_roll_back_newer_state() {
    use crate::house_control::{HouseControl, Service};
    use convergence_harness::{
        MockBridge, TempBridgeDir, enabled_preferences, fresh_base_ms, poll_until, state_json,
    };

    let bridge = MockBridge::start();
    let dir = TempBridgeDir::new("out-of-order", &bridge.endpoint());
    let preferences = enabled_preferences();
    let service = Service::new(dir.path().to_path_buf(), true);
    let mut house = HouseControl::default();
    let mut now = 1_800_000_000i64;
    let base_ms = fresh_base_ms();

    // Initial state: both lights OFF at ts = base_ms.
    bridge.push_reply(
        200,
        "OK",
        state_json(
            base_ms,
            &[
                ("pieza", "Pieza", false, true),
                ("cocina", "Cocina", false, true),
            ],
        ),
    );
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| h.snapshot().is_some(),
        "initial Ready snapshot",
    );

    // Toggle pieza ON -> confirmed at ts = base_ms + 2000.
    let ts_toggle_pieza = base_ms + 2_000;
    bridge.push_reply(
        200,
        "OK",
        state_json(
            ts_toggle_pieza,
            &[
                ("pieza", "Pieza", true, true),
                ("cocina", "Cocina", false, true),
            ],
        ),
    );
    assert_eq!(house.queue_light_toggle("pieza"), Ok(true));
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| !h.is_light_pending("pieza"),
        "pieza toggle confirmed",
    );
    assert!(house.snapshot().unwrap().lights[0].on);
    assert_eq!(house.pending_light_count(), 0);

    // Older background snapshot (ts = base_ms + 1000, pieza OFF) arrives after confirmation.
    let stale_refresh = bridge.push_hold(
        200,
        "OK",
        state_json(
            base_ms + 1_000,
            &[
                ("pieza", "Pieza", false, true),
                ("cocina", "Cocina", false, true),
            ],
        ),
    );
    now += 6;
    house.tick(&service, &preferences, crate::state::Page::Home, true, now);
    assert_eq!(stale_refresh.wait_arrived().path, "/v1/state");
    stale_refresh.release();

    // Queue toggle on cocina whose confirmation carries an older timestamp (ts = base_ms + 1500)
    // with pieza OFF; pending clears without rolling back pieza.
    bridge.push_reply(
        200,
        "OK",
        state_json(
            base_ms + 1_500,
            &[
                ("pieza", "Pieza", false, true),
                ("cocina", "Cocina", true, true),
            ],
        ),
    );
    assert_eq!(house.queue_light_toggle("cocina"), Ok(true));
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| !h.is_light_pending("cocina"),
        "older cocina confirmation drained",
    );
    let snap = house.snapshot().unwrap();
    assert!(
        snap.lights[0].on,
        "older snapshot or toggle confirmation rolled back pieza"
    );
    assert_eq!(snap.updated_at_ms, Some(ts_toggle_pieza));
    assert_eq!(house.pending_light_count(), 0);

    // Authoritative newer snapshot (ts = base_ms + 3000) converges both lights ON.
    let ts_final = base_ms + 3_000;
    bridge.push_reply(
        200,
        "OK",
        state_json(
            ts_final,
            &[
                ("pieza", "Pieza", true, true),
                ("cocina", "Cocina", true, true),
            ],
        ),
    );
    now += 6;
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| h.snapshot().and_then(|s| s.updated_at_ms) == Some(ts_final),
        "final authoritative convergence",
    );
    let snap = house.snapshot().unwrap();
    assert!(snap.lights[0].on && snap.lights[1].on);
    assert_eq!(snap.lights_on, 2);
    assert_eq!(house.pending_light_count(), 0);
    assert!(house.last_error().is_none());
    bridge.assert_all_authorized();
}

#[test]
fn bridge_reconnect_recovery_clears_unavailable_stale_error_and_pending_state() {
    use crate::house_control::{HouseControl, Service};
    use convergence_harness::{
        MockBridge, TempBridgeDir, enabled_preferences, fresh_base_ms, poll_until, state_json,
    };

    let bridge = MockBridge::start();
    let dir = TempBridgeDir::new("reconnect", &bridge.endpoint());
    let preferences = enabled_preferences();
    let service = Service::new(dir.path().to_path_buf(), true);
    let mut house = HouseControl::default();
    let mut now = 1_800_000_000i64;
    let base_ms = fresh_base_ms();

    // 1. Initial Ready snapshot (pieza OFF).
    bridge.push_reply(
        200,
        "OK",
        state_json(base_ms, &[("pieza", "Pieza", false, true)]),
    );
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| h.snapshot().is_some(),
        "initial Ready",
    );

    // 2. Toggle fails via dropped connection -> clears pending, records last_error, preserves state.
    bridge.push_drop();
    assert_eq!(house.queue_light_toggle("pieza"), Ok(true));
    assert!(house.is_light_pending("pieza"));
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| !h.is_light_pending("pieza"),
        "dropped toggle settled",
    );
    assert_eq!(house.last_error(), Some("houseControlCommandFailed"));
    assert_eq!(house.pending_light_count(), 0);
    assert!(!house.snapshot().unwrap().lights[0].on);

    // 3. Subsequent refresh also drops -> transitions into Status::Unavailable.
    bridge.push_drop();
    now += 6;
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| matches!(h.status(), Status::Unavailable { .. }),
        "bridge drop -> Unavailable",
    );
    assert_eq!(house.last_error(), Some("houseControlCommandFailed"));

    // 4. Bridge recovers after backoff -> clears Unavailable, last_error, and shows fresh state.
    let ts_recovered = base_ms + 2_000;
    bridge.push_reply(
        200,
        "OK",
        state_json(ts_recovered, &[("pieza", "Pieza", true, true)]),
    );
    now += 11;
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| h.snapshot().is_some(),
        "recovered Ready after reconnect",
    );
    assert!(house.last_error().is_none());
    assert_eq!(house.pending_light_count(), 0);
    assert!(house.snapshot().unwrap().lights[0].on);
    assert_eq!(house.snapshot().unwrap().lights_on, 1);

    // 5. A failed toggle followed by an identical healthy refresh must also clear stale last_error.
    bridge.push_reply(500, "Internal Server Error", "{\"error\":\"ha_timeout\"}");
    assert_eq!(house.queue_light_toggle("pieza"), Ok(false));
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| !h.is_light_pending("pieza"),
        "500 toggle settled",
    );
    assert_eq!(house.last_error(), Some("houseControlCommandFailed"));
    assert!(house.snapshot().unwrap().lights[0].on);

    bridge.push_reply(
        200,
        "OK",
        state_json(ts_recovered, &[("pieza", "Pieza", true, true)]),
    );
    now += 6;
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| h.last_error().is_none(),
        "identical healthy refresh cleared stale last_error",
    );
    assert!(house.snapshot().unwrap().lights[0].on);
    assert_eq!(house.snapshot().unwrap().lights_on, 1);
    assert_eq!(house.pending_light_count(), 0);
    bridge.assert_all_authorized();
}

#[test]
fn rapid_repeated_ok_presses_dedupe_pending_handle_superseded_and_multi_light_burst() {
    use crate::house_control::{HouseControl, Service};
    use convergence_harness::{
        MockBridge, TempBridgeDir, enabled_preferences, fresh_base_ms, poll_until, state_json,
    };

    let bridge = MockBridge::start();
    let dir = TempBridgeDir::new("rapid-toggle", &bridge.endpoint());
    let preferences = enabled_preferences();
    let service = Service::new(dir.path().to_path_buf(), true);
    let mut house = HouseControl::default();
    let now = 1_800_000_000i64;
    let base_ms = fresh_base_ms();

    // 1. Initial 4-light snapshot (all OFF).
    bridge.push_reply(
        200,
        "OK",
        state_json(
            base_ms,
            &[
                ("pieza", "Pieza", false, true),
                ("cocina", "Cocina", false, true),
                ("bano", "Baño", false, true),
                ("salon", "Salón", false, true),
            ],
        ),
    );
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| h.snapshot().is_some(),
        "initial 4-light Ready",
    );

    // 2. Rapid duplicate OK presses while pieza is pending send only one POST.
    let first_toggle = bridge.push_hold(
        200,
        "OK",
        state_json(
            base_ms + 1_000,
            &[
                ("pieza", "Pieza", true, true),
                ("cocina", "Cocina", false, true),
                ("bano", "Baño", false, true),
                ("salon", "Salón", false, true),
            ],
        ),
    );
    assert_eq!(house.queue_light_toggle("pieza"), Ok(true));
    assert_eq!(
        house.queue_light_toggle("pieza"),
        Err("houseControlLightPending")
    );
    assert_eq!(
        house.queue_light_toggle("pieza"),
        Err("houseControlLightPending")
    );
    house.tick(&service, &preferences, crate::state::Page::Home, true, now);
    let post1 = first_toggle.wait_arrived();
    assert_eq!(post1.method, "POST");
    assert_eq!(post1.path, "/v1/lights/pieza");
    assert!(post1.body.contains("\"on\":true"));
    assert_eq!(
        house.queue_light_toggle("pieza"),
        Err("houseControlLightPending")
    );
    first_toggle.release();
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| !h.is_light_pending("pieza"),
        "first pieza toggle confirmed",
    );
    assert!(house.snapshot().unwrap().lights[0].on);
    assert_eq!(house.pending_light_count(), 0);

    // 3. Sequential superseded intent: immediately toggle pieza back OFF.
    bridge.push_reply(
        200,
        "OK",
        state_json(
            base_ms + 2_000,
            &[
                ("pieza", "Pieza", false, true),
                ("cocina", "Cocina", false, true),
                ("bano", "Baño", false, true),
                ("salon", "Salón", false, true),
            ],
        ),
    );
    assert_eq!(house.queue_light_toggle("pieza"), Ok(false));
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| !h.is_light_pending("pieza"),
        "superseded pieza OFF confirmed",
    );
    assert!(!house.snapshot().unwrap().lights[0].on);
    assert_eq!(house.snapshot().unwrap().lights_on, 0);
    assert_eq!(house.pending_light_count(), 0);

    // 4. Rapid 4-light burst filling the sync_channel(4) worker queue in one tick.
    let burst_states = [
        (true, false, false, false),
        (true, true, false, false),
        (true, true, true, false),
        (true, true, true, true),
    ];
    for (idx, (p, c, b, s)) in burst_states.into_iter().enumerate() {
        bridge.push_reply(
            200,
            "OK",
            state_json(
                base_ms + 3_000 + idx as i64,
                &[
                    ("pieza", "Pieza", p, true),
                    ("cocina", "Cocina", c, true),
                    ("bano", "Baño", b, true),
                    ("salon", "Salón", s, true),
                ],
            ),
        );
    }
    for id in ["pieza", "cocina", "bano", "salon"] {
        assert_eq!(house.queue_light_toggle(id), Ok(true));
    }
    assert_eq!(house.pending_light_count(), 4);
    poll_until(
        &mut house,
        &service,
        &preferences,
        now,
        |h| h.pending_light_count() == 0,
        "4-light burst converged",
    );

    let snap = house.snapshot().unwrap();
    assert!(snap.lights.iter().all(|l| l.on));
    assert_eq!(snap.lights_on, 4);
    assert_eq!(house.pending_light_count(), 0);
    assert!(house.last_error().is_none());

    let requests = bridge.requests();
    let pieza_posts: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/v1/lights/pieza")
        .collect();
    assert_eq!(
        pieza_posts.len(),
        3,
        "expected exactly 3 pieza POSTs (initial ON, superseded OFF, burst ON)"
    );
    assert!(pieza_posts[0].body.contains("\"on\":true"));
    assert!(pieza_posts[1].body.contains("\"on\":false"));
    assert!(pieza_posts[2].body.contains("\"on\":true"));
    for id in ["cocina", "bano", "salon"] {
        let count = requests
            .iter()
            .filter(|r| r.method == "POST" && r.path == format!("/v1/lights/{id}"))
            .count();
        assert_eq!(count, 1, "expected exactly 1 POST for {id}");
    }
    bridge.assert_all_authorized();
}
