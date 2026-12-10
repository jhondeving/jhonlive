use std::collections::HashMap;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

pub struct DisplayInfo {
    pub id: u32,
    pub uuid: String,
    pub width: u32,
    pub height: u32,
}

pub struct WindowInfo {
    pub id: u32,
    pub title: String,
    pub app: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Default)]
pub struct ShareableContent {
    pub displays: Vec<DisplayInfo>,
    pub windows: Vec<WindowInfo>,
}

pub fn list_shareable() -> ShareableContent { ShareableContent::default() }
pub fn display_names() -> HashMap<u32, String> { HashMap::new() }
pub fn main_display_id() -> u32 { 0 }
pub fn list_cameras() -> Vec<DeviceInfo> {
    let Ok(entries) = std::fs::read_dir("/sys/class/video4linux") else { return Vec::new() };
    let mut devices: Vec<DeviceInfo> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let file_name = entry.file_name().into_string().ok()?;
            if !file_name.starts_with("video") {
                return None;
            }
            let name = std::fs::read_to_string(entry.path().join("name"))
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| file_name.clone());
            Some(DeviceInfo { id: format!("/dev/{file_name}"), name })
        })
        .collect();
    devices.sort_by(|a, b| a.id.cmp(&b.id));
    devices
}
#[allow(dead_code)]
pub fn screen_permission() -> bool { true }
#[allow(dead_code)]
pub fn request_screen_permission() {}

fn pactl(args: &[&str]) -> Option<String> {
    let output = Command::new("pactl").args(args).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Caché ligera de dispositivos PulseAudio/PipeWire (TTL 5 s) para evitar
/// múltiples `fork+exec` de `pactl` y parses JSON en cada tick de 1 Hz.
struct MicCache {
    fetched: Instant,
    mics: Vec<DeviceInfo>,
    default_mic: Option<DeviceInfo>,
}

static MIC_CACHE: Mutex<Option<MicCache>> = Mutex::new(None);
const MIC_CACHE_TTL: Duration = Duration::from_secs(5);

fn probe_microphones_cached() -> (Vec<DeviceInfo>, Option<DeviceInfo>) {
    if let Ok(guard) = MIC_CACHE.lock()
        && let Some(cache) = guard.as_ref()
        && cache.fetched.elapsed() < MIC_CACHE_TTL
    {
        return (cache.mics.clone(), cache.default_mic.clone());
    }

    let mics = pactl(&["--format=json", "list", "sources"])
        .and_then(|out| serde_json::from_str::<Vec<serde_json::Value>>(&out).ok())
        .map(|sources| {
            sources
                .iter()
                .filter_map(|source| {
                    let id = source["name"].as_str()?;
                    if id.ends_with(".monitor") {
                        return None;
                    }
                    let name = source["description"].as_str().unwrap_or(id);
                    Some(DeviceInfo { id: id.into(), name: name.into() })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let default_id = pactl(&["get-default-source"]).map(|s| s.trim().to_string());
    let default_mic = default_id
        .as_deref()
        .and_then(|id| mics.iter().find(|device| device.id == id).cloned());

    if let Ok(mut guard) = MIC_CACHE.lock() {
        *guard = Some(MicCache {
            fetched: Instant::now(),
            mics: mics.clone(),
            default_mic: default_mic.clone(),
        });
    }
    (mics, default_mic)
}

pub fn list_microphones() -> Vec<DeviceInfo> {
    probe_microphones_cached().0
}

pub fn default_microphone() -> Option<DeviceInfo> {
    probe_microphones_cached().1
}

pub fn name_from_unique_id(id: &str) -> Option<String> {
    probe_microphones_cached().0.into_iter().find(|device| device.id == id).map(|device| device.name)
}
