//! Swoop desktop: a command bar (shortcut), a live overlay and a tray icon around
//! the same runtime the `swoop` command uses.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod state;
mod ui;
mod windows;

use swoop_runtime::Settings;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, WindowEvent};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

use state::AppState;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("SWOOP_LOG")
                .unwrap_or_else(|_| "swoop=info,swoop_desktop=info,warn".into()),
        )
        .init();

    let app = tauri::Builder::default()
        // Launching Swoop again shows the running one: `swoop-desktop --settings`
        // opens its settings (handy for launchers), anything else the command bar.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if wants_settings(&args) {
                windows::open_settings(app);
            } else {
                windows::show_hud(app);
            }
        }))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            commands::get_state,
            commands::get_live,
            commands::submit,
            commands::stop,
            commands::decide,
            commands::new_conversation,
            commands::hide_hud,
            commands::hide_overlay,
            commands::open_settings,
            commands::set_interactive,
            commands::providers,
            commands::save_settings,
            commands::set_api_key,
            commands::delete_api_key,
            commands::login_openrouter,
            commands::open_key_page,
            commands::doctor,
            commands::speed,
        ])
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let settings = Settings::load().unwrap_or_else(|e| {
                tracing::warn!("{e}; using the defaults");
                Settings::default()
            });
            app.manage(AppState::new(settings.clone()));

            let handle = app.handle().clone();
            windows::create(&handle)?;
            create_tray(&handle)?;
            register_hotkey(&handle, &settings.hotkey);
            tauri::async_runtime::block_on(async { state::start_runtime(&handle) });
            windows::spawn_region_watcher(handle.clone());

            let args: Vec<String> = std::env::args().collect();
            if app.state::<AppState>().handle().is_some() && !wants_settings(&args) {
                windows::show_hud(&handle);
            } else {
                windows::open_settings(&handle);
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing a window only hides it; Swoop keeps running in the tray.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building Swoop");

    app.run(|_app, event| {
        if let RunEvent::ExitRequested {
            code: None, api, ..
        } = event
        {
            api.prevent_exit();
        }
    });
}

/// The same shortcut opens the command bar, and stops Swoop while it works.
pub fn register_hotkey(app: &AppHandle, hotkey: &str) {
    let gs = app.global_shortcut();
    let _ = gs.unregister_all();
    let result = gs.on_shortcut(hotkey, |app, _shortcut, event| {
        if event.state != ShortcutState::Pressed {
            return;
        }
        let state = app.state::<AppState>();
        match state.handle() {
            Some(h) if h.is_busy() => h.stop(),
            _ => windows::toggle_hud(app),
        }
    });
    *app.state::<AppState>().hotkey_error.lock().unwrap() = result.err().map(|e| {
        format!("The shortcut {hotkey} is not available ({e}). Pick another in Settings.")
    });
}

fn spanish() -> bool {
    sys_locale::get_locale().is_some_and(|l| l.to_lowercase().starts_with("es"))
}

fn create_tray(app: &AppHandle) -> tauri::Result<()> {
    let es = spanish();
    let tr = |en: &'static str, es_text: &'static str| if es { es_text } else { en };
    let ask = MenuItem::with_id(
        app,
        "ask",
        tr("Ask Swoop…", "Pedir a Swoop…"),
        true,
        None::<&str>,
    )?;
    let stop = MenuItem::with_id(app, "stop", tr("Stop", "Detener"), true, None::<&str>)?;
    let new = MenuItem::with_id(
        app,
        "new",
        tr("New conversation", "Nueva conversación"),
        true,
        None::<&str>,
    )?;
    let settings = MenuItem::with_id(
        app,
        "settings",
        tr("Settings…", "Ajustes…"),
        true,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(
        app,
        "quit",
        tr("Quit Swoop", "Salir de Swoop"),
        true,
        None::<&str>,
    )?;
    let menu = Menu::with_items(
        app,
        &[
            &ask,
            &stop,
            &PredefinedMenuItem::separator(app)?,
            &new,
            &settings,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;

    let mut tray = TrayIconBuilder::with_id("swoop")
        .tooltip("Swoop")
        .menu(&menu)
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_menu_event(|app, event| {
            let state = app.state::<AppState>();
            match event.id.as_ref() {
                "ask" => windows::show_hud(app),
                "stop" => {
                    if let Some(h) = state.handle() {
                        h.stop();
                    }
                }
                "new" => {
                    if let Some(h) = state.handle() {
                        h.new_conversation();
                    }
                }
                "settings" => windows::open_settings(app),
                "quit" => {
                    if let Some(h) = state.handle() {
                        h.stop();
                    }
                    app.exit(0);
                }
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                windows::toggle_hud(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

fn wants_settings(args: &[String]) -> bool {
    args.iter().skip(1).any(|a| a == "--settings")
}
