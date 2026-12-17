//! What the web frontend can ask the backend to do.

use std::time::Duration;

use serde::Serialize;
use swoop_providers::{auth, PRESETS};
use swoop_runtime::Settings;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::state::{self, AppState, CssRect, Live, Snapshot, SpeedReport};
use crate::windows;

type Res<T> = Result<T, String>;

#[tauri::command]
pub fn get_state(state: State<'_, AppState>) -> Snapshot {
    state.snapshot()
}

#[tauri::command]
pub fn get_live(state: State<'_, AppState>) -> Live {
    state.live()
}

/// Run a task, or correct the running one.
#[tauri::command]
pub async fn submit(app: AppHandle, text: String) -> Res<()> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return Ok(());
    }
    let handle = app
        .state::<AppState>()
        .handle()
        .ok_or_else(|| "Connect an AI first (Settings).".to_string())?;
    windows::hide_hud(&app);
    {
        let state = app.state::<AppState>();
        state
            .overlay_gen
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if !handle.is_busy() {
            state.live.lock().unwrap().instruction = text.clone();
        }
    }
    let _ = app.emit("swoop:submitted", &text);
    windows::show_overlay(&app);
    // Let the keyboard go back to the app the person was using.
    tokio::time::sleep(Duration::from_millis(180)).await;
    handle.submit(text);
    Ok(())
}

#[tauri::command]
pub fn stop(state: State<'_, AppState>) {
    if let Some(h) = state.handle() {
        h.stop();
    }
}

#[tauri::command]
pub fn decide(state: State<'_, AppState>, approve: bool) -> bool {
    state.handle().is_some_and(|h| h.decide(approve))
}

#[tauri::command]
pub fn new_conversation(state: State<'_, AppState>) {
    if let Some(h) = state.handle() {
        h.new_conversation();
    }
}

#[tauri::command]
pub fn hide_hud(app: AppHandle) {
    windows::hide_hud(&app);
}

/// The × on a finished task.
#[tauri::command]
pub fn hide_overlay(app: AppHandle) {
    if !app.state::<AppState>().is_busy() {
        windows::hide_overlay(&app);
    }
}

#[tauri::command]
pub fn open_settings(app: AppHandle) {
    windows::hide_hud(&app);
    windows::open_settings(&app);
}

#[tauri::command]
pub fn set_interactive(state: State<'_, AppState>, rects: Vec<CssRect>) {
    *state.interactive.lock().unwrap() = rects;
}

#[derive(Serialize)]
pub struct ProviderInfo {
    id: &'static str,
    label: &'static str,
    base_url: &'static str,
    default_model: Option<&'static str>,
    needs_key: bool,
    oauth: bool,
    key_url: Option<&'static str>,
    /// Where the key comes from: "env", "keychain", or none.
    key_source: Option<&'static str>,
}

#[tauri::command]
pub async fn providers() -> Vec<ProviderInfo> {
    // The keychain can be slow (it may ask the OS); keep it off the UI thread.
    tauri::async_runtime::spawn_blocking(|| {
        PRESETS
            .iter()
            .map(|p| {
                let from_env = p
                    .key_env
                    .iter()
                    .any(|v| std::env::var(v).is_ok_and(|k| !k.trim().is_empty()));
                let key_source = if from_env {
                    Some("env")
                } else if p.needs_key && auth::stored_key(p.id).is_some() {
                    Some("keychain")
                } else {
                    None
                };
                ProviderInfo {
                    id: p.id,
                    label: p.label,
                    base_url: p.base_url,
                    default_model: p.default_model,
                    needs_key: p.needs_key,
                    oauth: p.oauth,
                    key_url: p.key_url,
                    key_source,
                }
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// Save settings to disk and restart Swoop with them.
#[tauri::command]
pub async fn save_settings(app: AppHandle, settings: Settings) -> Res<Snapshot> {
    let state = app.state::<AppState>();
    if state.is_busy() {
        return Err("Stop the current task before changing settings.".into());
    }
    settings.save()?;
    let old_hotkey = {
        let mut s = state.settings.lock().unwrap();
        let old = s.hotkey.clone();
        *s = settings.clone();
        old
    };
    if old_hotkey != settings.hotkey {
        crate::register_hotkey(&app, &settings.hotkey);
    }
    state::start_runtime(&app);
    Ok(app.state::<AppState>().snapshot())
}

#[tauri::command]
pub async fn set_api_key(app: AppHandle, provider: String, key: String) -> Res<Snapshot> {
    let key = key.trim().to_string();
    if key.is_empty() {
        return Err("The key is empty.".into());
    }
    let p = provider.clone();
    tauri::async_runtime::spawn_blocking(move || auth::store_key(&p, &key))
        .await
        .map_err(|e| e.to_string())??;
    restart_if_idle(&app);
    Ok(app.state::<AppState>().snapshot())
}

#[tauri::command]
pub async fn delete_api_key(app: AppHandle, provider: String) -> Res<Snapshot> {
    tauri::async_runtime::spawn_blocking(move || auth::delete_key(&provider))
        .await
        .map_err(|e| e.to_string())??;
    restart_if_idle(&app);
    Ok(app.state::<AppState>().snapshot())
}

/// Sign in with OpenRouter in the browser; the key goes to the system keychain.
#[tauri::command]
pub async fn login_openrouter(app: AppHandle) -> Res<Snapshot> {
    let key = auth::openrouter_login(|url| open::that(url).map_err(|e| e.to_string()))
        .await
        .map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || auth::store_key("openrouter", &key))
        .await
        .map_err(|e| e.to_string())??;
    restart_if_idle(&app);
    Ok(app.state::<AppState>().snapshot())
}

/// Open the provider's page for creating an API key.
#[tauri::command]
pub fn open_key_page(provider: String) -> Res<()> {
    let url = swoop_providers::preset(&provider)
        .and_then(|p| p.key_url)
        .ok_or("This provider has no key page.")?;
    open::that(url).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn doctor(state: State<'_, AppState>) -> Res<Vec<swoop_runtime::Check>> {
    let settings = state.settings.lock().unwrap().clone();
    tauri::async_runtime::spawn_blocking(move || swoop_runtime::doctor(&settings))
        .await
        .map_err(|e| e.to_string())
}

/// Timings of the recent tasks, for the Speed section of the settings.
#[tauri::command]
pub fn speed(state: State<'_, AppState>) -> SpeedReport {
    let dir = state
        .settings
        .lock()
        .unwrap()
        .trace_dir()
        .map(|d| d.display().to_string());
    SpeedReport::new(&state.traces.lock().unwrap(), dir)
}

fn restart_if_idle(app: &AppHandle) {
    if !app.state::<AppState>().is_busy() {
        state::start_runtime(app);
    }
}
