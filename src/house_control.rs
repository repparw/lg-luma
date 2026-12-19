//! Optional House Control Home widget backed by an authenticated companion helper.
//!
//! Home Assistant URLs, tokens, and credentials stay off the TV inside the
//! private companion helper. Luma reads sanitized light state and bounded
//! preview PNGs and sends explicit allowlisted on/off intents off the SDL
//! render/input thread.

use crate::{
    model::{HomeWidget, Preferences, WidgetPosition, valid_app_id},
    state::Page,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Mutex, mpsc},
    thread,
    time::Duration,
};

pub const DEFAULT_COMPANION_APP_ID: &str = "dev.housecontrol.webos";
pub const BRIDGE_CONFIG_FILENAME: &str = "house-control-bridge.json";
pub const MAX_PREVIEW_DIMENSION: u32 = 512;
pub const MAX_PREVIEW_BYTES: usize = 256 * 1024;
pub const MAX_JSON_BYTES: usize = 64 * 1024;
pub const MAX_LIGHTS: usize = 4;
pub const STALE_AFTER_SECS: i64 = 120;
const BRIDGE_REFRESH_SECS: i64 = 5;
const BRIDGE_MAX_BACKOFF_SECS: i64 = 30;
const MAX_LABEL_CHARS: usize = 48;
const MAX_ID_CHARS: usize = 32;
const MIN_BEARER_LEN: usize = 16;
const PNG_MAGIC: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    pub position: WidgetPosition,
    pub companion_app_id: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            position: HomeWidget::HouseControl.default_position(),
            companion_app_id: DEFAULT_COMPANION_APP_ID.into(),
        }
    }
}

impl Settings {
    pub fn sanitize(&mut self) {
        let trimmed = self.companion_app_id.trim();
        if valid_app_id(trimmed) {
            self.companion_app_id = trimmed.to_owned();
        } else {
            self.companion_app_id = DEFAULT_COMPANION_APP_ID.into();
        }
    }

    pub fn resolved_app_id(&self) -> &str {
        let trimmed = self.companion_app_id.trim();
        if valid_app_id(trimmed) {
            trimmed
        } else {
            DEFAULT_COMPANION_APP_ID
        }
    }
}

pub fn deserialize_settings<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Settings, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(deserializer)?).unwrap_or_default())
}

/// Private per-device bridge config loaded from `<prefs_dir>/house-control-bridge.json` (0600).
/// Never stored in `preferences.json`, never logged, never rendered in UI, and never holds HA
/// credentials—only a narrow revocable widget bearer token for the companion helper.
#[derive(Clone, Deserialize)]
struct RawBridgeConfig {
    endpoint: String,
    bearer_token: String,
}

#[derive(Clone)]
pub struct BridgeConfig {
    endpoint: String,
    bearer_token: String,
}

impl BridgeConfig {
    pub fn validated(endpoint: &str, bearer_token: &str) -> Option<Self> {
        let endpoint = endpoint.trim().trim_end_matches('/');
        let valid_scheme = endpoint.starts_with("http://") || endpoint.starts_with("https://");
        let bearer_token = bearer_token.trim();
        if !valid_scheme
            || endpoint.len() > 256
            || endpoint.chars().any(char::is_control)
            || endpoint.chars().any(char::is_whitespace)
            || bearer_token.len() < MIN_BEARER_LEN
            || bearer_token.len() > 256
            || bearer_token.chars().any(char::is_control)
        {
            return None;
        }
        Some(Self {
            endpoint: endpoint.to_owned(),
            bearer_token: bearer_token.to_owned(),
        })
    }

    pub fn load_from_dir(dir: &Path) -> Option<Self> {
        let path = dir.join(BRIDGE_CONFIG_FILENAME);
        let raw = fs::read_to_string(path).ok()?;
        if raw.len() > 4096 {
            return None;
        }
        let parsed: RawBridgeConfig = serde_json::from_str(&raw).ok()?;
        Self::validated(&parsed.endpoint, &parsed.bearer_token)
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

pub fn valid_light_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_CHARS
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LightControl {
    pub id: String,
    pub name: String,
    pub on: bool,
    pub available: bool,
}

impl LightControl {
    pub fn sanitized(
        id: impl Into<String>,
        name: impl Into<String>,
        on: bool,
        available: bool,
    ) -> Option<Self> {
        let id = id.into().trim().to_ascii_lowercase();
        let name: String = name
            .into()
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_LABEL_CHARS)
            .collect();
        if !valid_light_id(&id) || name.is_empty() {
            return None;
        }
        Some(Self {
            id,
            name,
            on: available && on,
            available,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewImage {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub byte_len: usize,
}

impl PreviewImage {
    pub fn validated(
        path: impl Into<String>,
        width: u32,
        height: u32,
        byte_len: usize,
    ) -> Option<Self> {
        let path = path.into();
        if path.trim().is_empty()
            || width == 0
            || height == 0
            || width > MAX_PREVIEW_DIMENSION
            || height > MAX_PREVIEW_DIMENSION
            || byte_len == 0
            || byte_len > MAX_PREVIEW_BYTES
        {
            return None;
        }
        Some(Self {
            path,
            width,
            height,
            byte_len,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub home_name: Option<String>,
    pub lights_on: u16,
    pub lights_total: u16,
    pub updated_at_ms: Option<i64>,
    pub preview: Option<PreviewImage>,
    pub lights: Vec<LightControl>,
    pub stale: bool,
}

impl Snapshot {
    pub fn sanitized(mut self) -> Self {
        self.home_name = self.home_name.and_then(|name| {
            let cleaned: String = name
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(MAX_LABEL_CHARS)
                .collect();
            (!cleaned.is_empty()).then_some(cleaned)
        });
        self.lights_on = self.lights_on.min(self.lights_total);
        self.updated_at_ms = self.updated_at_ms.filter(|ts| *ts > 0);
        self.preview = self.preview.and_then(|image| {
            PreviewImage::validated(image.path, image.width, image.height, image.byte_len)
        });
        let mut seen_lights = BTreeSet::new();
        self.lights = self
            .lights
            .into_iter()
            .filter_map(|light| {
                LightControl::sanitized(light.id, light.name, light.on, light.available)
            })
            .filter(|light| seen_lights.insert(light.id.clone()))
            .take(MAX_LIGHTS)
            .collect();
        self
    }

    pub fn updated_secs(&self) -> Option<i64> {
        self.updated_at_ms.map(|ms| ms / 1000)
    }

    pub fn is_stale(&self, now_secs: i64) -> bool {
        if self.stale {
            return true;
        }
        self.updated_secs()
            .is_some_and(|ts| now_secs.saturating_sub(ts) >= STALE_AFTER_SECS)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Unavailable { reason_key: &'static str },
    Ready(Snapshot),
}

impl Default for Status {
    fn default() -> Self {
        Self::Unavailable {
            reason_key: "houseControlUnavailable",
        }
    }
}

pub fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || bytes.len() > MAX_PREVIEW_BYTES {
        return None;
    }
    if bytes[0..8] != PNG_MAGIC || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    if width == 0 || height == 0 || width > MAX_PREVIEW_DIMENSION || height > MAX_PREVIEW_DIMENSION
    {
        return None;
    }
    Some((width, height))
}

pub fn write_preview_png(preview_dir: &Path, key: i64, bytes: &[u8]) -> Option<String> {
    fs::create_dir_all(preview_dir).ok()?;
    let target_name = format!("house-control-preview-{key}.png");
    let target_path = preview_dir.join(&target_name);
    if !target_path.exists() {
        let temp_path = preview_dir.join(format!(".{target_name}.{}.tmp", std::process::id()));
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp_path)
                .ok()?;
            file.write_all(bytes).ok()?;
            let _ = file.sync_all();
        }
        #[cfg(not(unix))]
        {
            fs::write(&temp_path, bytes).ok()?;
        }
        if fs::rename(&temp_path, &target_path).is_err() {
            let _ = fs::remove_file(&temp_path);
            return None;
        }
        if let Ok(entries) = fs::read_dir(preview_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("house-control-preview-")
                    && name.ends_with(".png")
                    && name != target_name
                {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }
    Some(target_path.to_string_lossy().into_owned())
}

fn latest_cached_preview(preview_dir: &Path) -> Option<PreviewImage> {
    let mut best: Option<(String, PathBuf)> = None;
    let entries = fs::read_dir(preview_dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("house-control-preview-")
            && name.ends_with(".png")
            && best.as_ref().is_none_or(|(prev, _)| name > *prev)
        {
            best = Some((name, entry.path()));
        }
    }
    let (_, path) = best?;
    let bytes = fs::read(&path).ok()?;
    let (width, height) = png_dimensions(&bytes)?;
    PreviewImage::validated(
        path.to_string_lossy().into_owned(),
        width,
        height,
        bytes.len(),
    )
}

/// Strictly parse and validate a reply from the authenticated companion helper
/// (`GET /v1/state` or `POST /v1/lights/:id`).
pub fn parse_helper_state(
    payload: &Value,
    preview: Option<PreviewImage>,
    now_secs: i64,
) -> Option<Status> {
    let obj = payload.as_object()?;
    if obj.get("source").and_then(Value::as_str) != Some("homeassistant") {
        return None;
    }
    let updated_at_ms = obj
        .get("updatedAtMs")
        .and_then(Value::as_i64)
        .filter(|ts| *ts > 0)?;
    let lights_total = obj
        .get("lightsTotal")
        .and_then(Value::as_u64)
        .and_then(|v| u16::try_from(v).ok())?;
    let lights_on = obj
        .get("lightsOn")
        .and_then(Value::as_u64)
        .and_then(|v| u16::try_from(v).ok())?;
    let home_name = obj
        .get("homeName")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let lights = obj
        .get("lights")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let id = item.get("id")?.as_str()?;
                    let name = item.get("name")?.as_str()?;
                    let on = item.get("on")?.as_bool()?;
                    let available = item
                        .get("available")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    LightControl::sanitized(id, name, on, available)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let age_secs = now_secs.saturating_sub(updated_at_ms / 1000);
    Some(Status::Ready(
        Snapshot {
            home_name,
            lights_on,
            lights_total,
            updated_at_ms: Some(updated_at_ms),
            preview,
            lights,
            stale: age_secs >= STALE_AFTER_SECS,
        }
        .sanitized(),
    ))
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(4)))
        .max_redirects(0)
        .proxy(None)
        .build()
        .new_agent()
}

fn read_bounded_bytes(mut reader: impl Read, limit: usize) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    reader
        .by_ref()
        .take((limit + 1) as u64)
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() <= limit).then_some(buf)
}

fn fetch_helper_preview(
    agent: &ureq::Agent,
    config: &BridgeConfig,
    preview_dir: &Path,
    cache_key: i64,
) -> Option<PreviewImage> {
    let url = format!("{}/v1/preview.png", config.endpoint());
    let auth = format!("Bearer {}", config.bearer_token);
    let resp = agent.get(&url).header("Authorization", &auth).call().ok()?;
    let bytes = read_bounded_bytes(resp.into_body().into_reader(), MAX_PREVIEW_BYTES)?;
    let (width, height) = png_dimensions(&bytes)?;
    let path = write_preview_png(preview_dir, cache_key, &bytes)?;
    PreviewImage::validated(path, width, height, bytes.len())
}

fn fetch_helper_state(agent: &ureq::Agent, config: &BridgeConfig, preview_dir: &Path) -> Status {
    let now_secs = time::OffsetDateTime::now_utc().unix_timestamp();
    let url = format!("{}/v1/state", config.endpoint());
    let auth = format!("Bearer {}", config.bearer_token);
    let Ok(resp) = agent.get(&url).header("Authorization", &auth).call() else {
        return Status::default();
    };
    let Some(bytes) = read_bounded_bytes(resp.into_body().into_reader(), MAX_JSON_BYTES) else {
        return Status::default();
    };
    let Ok(payload) = serde_json::from_slice::<Value>(&bytes) else {
        return Status::default();
    };
    let has_preview = payload
        .get("hasPreview")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let updated_at_ms = payload
        .get("updatedAtMs")
        .and_then(Value::as_i64)
        .unwrap_or(now_secs * 1000);
    let preview = if has_preview {
        fetch_helper_preview(agent, config, preview_dir, updated_at_ms)
            .or_else(|| latest_cached_preview(preview_dir))
    } else {
        latest_cached_preview(preview_dir)
    };
    parse_helper_state(&payload, preview, now_secs).unwrap_or_default()
}

fn post_helper_light(
    agent: &ureq::Agent,
    config: &BridgeConfig,
    preview_dir: &Path,
    id: &str,
    on: bool,
) -> Result<Status, &'static str> {
    if !valid_light_id(id) {
        return Err("houseControlCommandFailed");
    }
    let now_secs = time::OffsetDateTime::now_utc().unix_timestamp();
    let url = format!("{}/v1/lights/{id}", config.endpoint());
    let auth = format!("Bearer {}", config.bearer_token);
    let body = serde_json::json!({ "on": on }).to_string();
    let resp = agent
        .post(&url)
        .header("Authorization", &auth)
        .header("Content-Type", "application/json")
        .send(body.as_bytes())
        .map_err(|_| "houseControlCommandFailed")?;
    let bytes = read_bounded_bytes(resp.into_body().into_reader(), MAX_JSON_BYTES)
        .ok_or("houseControlCommandFailed")?;
    let payload: Value = serde_json::from_slice(&bytes).map_err(|_| "houseControlCommandFailed")?;
    let preview = latest_cached_preview(preview_dir);
    parse_helper_state(&payload, preview, now_secs).ok_or("houseControlCommandFailed")
}

enum WorkerRequest {
    Refresh,
    SetLight { id: String, on: bool },
}

pub enum WorkerResponse {
    Refreshed(Status),
    LightCommand {
        id: String,
        result: Result<Status, &'static str>,
    },
}

/// Off-render-thread worker for the authenticated companion helper.
pub struct Service {
    enabled: bool,
    sender: Mutex<Option<mpsc::SyncSender<WorkerRequest>>>,
    receiver: Mutex<Option<mpsc::Receiver<WorkerResponse>>>,
    preview_dir: PathBuf,
}

impl Service {
    pub fn new(preview_dir: PathBuf, enabled: bool) -> Self {
        Self {
            enabled,
            sender: Mutex::new(None),
            receiver: Mutex::new(None),
            preview_dir,
        }
    }

    fn ensure_worker(&self) {
        if !self.enabled {
            return;
        }
        let mut guard = self.sender.lock().unwrap();
        if guard.is_some() {
            return;
        }
        let (req_tx, req_rx) = mpsc::sync_channel::<WorkerRequest>(4);
        let (res_tx, res_rx) = mpsc::channel::<WorkerResponse>();
        let preview_dir = self.preview_dir.clone();
        if thread::Builder::new()
            .name("luma-house-bridge".into())
            .spawn(move || {
                let agent = http_agent();
                while let Ok(request) = req_rx.recv() {
                    let config = BridgeConfig::load_from_dir(&preview_dir);
                    let response = match request {
                        WorkerRequest::Refresh => {
                            let status = if let Some(cfg) = config.as_ref() {
                                fetch_helper_state(&agent, cfg, &preview_dir)
                            } else {
                                Status::default()
                            };
                            WorkerResponse::Refreshed(status)
                        }
                        WorkerRequest::SetLight { id, on } => {
                            let result = if let Some(cfg) = config.as_ref() {
                                post_helper_light(&agent, cfg, &preview_dir, &id, on)
                            } else {
                                Err("houseControlUnavailable")
                            };
                            WorkerResponse::LightCommand { id, result }
                        }
                    };
                    if res_tx.send(response).is_err() {
                        break;
                    }
                }
            })
            .is_ok()
        {
            *guard = Some(req_tx);
            *self.receiver.lock().unwrap() = Some(res_rx);
        }
    }

    pub fn request_refresh(&self) -> bool {
        if !self.enabled {
            return false;
        }
        self.ensure_worker();
        self.sender
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|tx| tx.try_send(WorkerRequest::Refresh).is_ok())
    }

    pub fn set_light(&self, id: String, on: bool) -> bool {
        if !self.enabled || !valid_light_id(&id) {
            return false;
        }
        self.ensure_worker();
        self.sender
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|tx| tx.try_send(WorkerRequest::SetLight { id, on }).is_ok())
    }

    pub fn drain_results(&self) -> Vec<WorkerResponse> {
        let guard = self.receiver.lock().unwrap();
        let Some(rx) = guard.as_ref() else {
            return vec![];
        };
        let mut out = Vec::new();
        while let Ok(item) = rx.try_recv() {
            out.push(item);
        }
        out
    }
}

fn is_older_snapshot(current: Option<&Snapshot>, incoming: &Snapshot) -> bool {
    match (
        current.and_then(|snapshot| snapshot.updated_at_ms),
        incoming.updated_at_ms,
    ) {
        (Some(current_ts), Some(incoming_ts)) => incoming_ts < current_ts,
        _ => false,
    }
}

pub struct HouseControl {
    status: Status,
    pending_lights: BTreeSet<String>,
    queued_commands: Vec<(String, bool)>,
    last_error: Option<&'static str>,
    next_poll: i64,
    backoff_secs: i64,
    pending_refresh: bool,
    was_visible: bool,
}

impl Default for HouseControl {
    fn default() -> Self {
        Self {
            status: Status::default(),
            pending_lights: BTreeSet::new(),
            queued_commands: Vec::new(),
            last_error: None,
            next_poll: 0,
            backoff_secs: BRIDGE_REFRESH_SECS,
            pending_refresh: false,
            was_visible: false,
        }
    }
}

impl HouseControl {
    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        match &self.status {
            Status::Ready(snapshot) => Some(snapshot),
            Status::Unavailable { .. } => None,
        }
    }

    pub fn interactive_lights(&self) -> &[LightControl] {
        self.snapshot()
            .map_or(&[], |snapshot| snapshot.lights.as_slice())
    }

    pub fn is_light_pending(&self, id: &str) -> bool {
        self.pending_lights.contains(id)
    }

    pub fn last_error(&self) -> Option<&'static str> {
        self.last_error
    }

    pub fn clear_error(&mut self) {
        self.last_error = None;
    }

    /// Validate and mark an allowlisted light command pending; returns explicit `(id, target_on)`
    /// to dispatch to the off-thread `Service` worker.
    pub fn prepare_light_toggle(&mut self, light_id: &str) -> Result<(String, bool), &'static str> {
        let Some(snapshot) = self.snapshot() else {
            self.last_error = Some("houseControlUnavailable");
            return Err("houseControlUnavailable");
        };
        let Some(light) = snapshot.lights.iter().find(|l| l.id == light_id) else {
            self.last_error = Some("houseControlCommandFailed");
            return Err("houseControlCommandFailed");
        };
        if !light.available {
            self.last_error = Some("houseControlLightOffline");
            return Err("houseControlLightOffline");
        }
        if self.pending_lights.contains(&light.id) {
            return Err("houseControlLightPending");
        }
        let target_on = !light.on;
        let id = light.id.clone();
        self.pending_lights.insert(id.clone());
        self.last_error = None;
        Ok((id, target_on))
    }

    pub fn apply_light_command_result(
        &mut self,
        light_id: &str,
        result: Result<Status, &'static str>,
    ) -> bool {
        let _ = self.pending_lights.remove(light_id);
        match result {
            Ok(Status::Ready(snapshot)) => {
                let sanitized = snapshot.sanitized();
                self.backoff_secs = BRIDGE_REFRESH_SECS;
                if !is_older_snapshot(self.snapshot(), &sanitized) {
                    self.status = Status::Ready(sanitized);
                    self.last_error = None;
                }
                true
            }
            Ok(Status::Unavailable { reason_key }) => {
                self.last_error = Some(reason_key);
                true
            }
            Err(reason_key) => {
                self.last_error = Some(reason_key);
                true
            }
        }
    }

    /// Validate, mark pending, and enqueue an explicit on/off command for the off-thread worker.
    pub fn queue_light_toggle(&mut self, light_id: &str) -> Result<bool, &'static str> {
        let (id, target_on) = self.prepare_light_toggle(light_id)?;
        self.queued_commands.push((id, target_on));
        Ok(target_on)
    }

    pub fn tick(
        &mut self,
        service: &Service,
        preferences: &Preferences,
        page: Page,
        visible: bool,
        now: i64,
    ) -> bool {
        let mut changed = false;
        for (id, target_on) in std::mem::take(&mut self.queued_commands) {
            if !service.set_light(id.clone(), target_on) {
                changed |= self.apply_light_command_result(&id, Err("houseControlUnavailable"));
            }
        }
        for response in service.drain_results() {
            match response {
                WorkerResponse::Refreshed(next_status) => {
                    self.pending_refresh = false;
                    match &next_status {
                        Status::Ready(next_snapshot) => {
                            self.backoff_secs = BRIDGE_REFRESH_SECS;
                            self.next_poll = now.saturating_add(self.backoff_secs);
                            if !is_older_snapshot(self.snapshot(), next_snapshot) {
                                if self.status != next_status {
                                    self.status = next_status;
                                    changed = true;
                                }
                                if self.last_error.take().is_some() {
                                    changed = true;
                                }
                            }
                        }
                        Status::Unavailable { .. } => {
                            self.backoff_secs =
                                (self.backoff_secs * 2).min(BRIDGE_MAX_BACKOFF_SECS);
                            self.next_poll = now.saturating_add(self.backoff_secs);
                            if self.status != next_status {
                                self.status = next_status;
                                changed = true;
                            }
                        }
                    }
                }
                WorkerResponse::LightCommand { id, result } => {
                    changed |= self.apply_light_command_result(&id, result);
                }
            }
        }
        let active =
            visible && page == Page::Home && preferences.has_widget(HomeWidget::HouseControl);
        if !active {
            self.was_visible = false;
            return changed;
        }
        let became_visible = !self.was_visible;
        self.was_visible = true;
        if became_visible {
            self.backoff_secs = BRIDGE_REFRESH_SECS;
        }
        if !self.pending_refresh
            && (became_visible || now >= self.next_poll)
            && service.request_refresh()
        {
            self.pending_refresh = true;
            self.next_poll = now.saturating_add(self.backoff_secs);
        }
        changed
    }

    #[cfg(test)]
    pub fn pending_light_count(&self) -> usize {
        self.pending_lights.len()
    }

    #[cfg(test)]
    pub fn set_status(&mut self, status: Status) {
        self.status = match status {
            Status::Ready(snapshot) => {
                self.last_error = None;
                Status::Ready(snapshot.sanitized())
            }
            Status::Unavailable { reason_key } => Status::Unavailable { reason_key },
        };
    }
}
