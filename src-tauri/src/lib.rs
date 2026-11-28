mod bridge;
mod commands;
mod engine;
mod model;

use std::sync::Arc;

use engine::Engine;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, WindowEvent};

pub struct AppState {
    pub engine: Arc<Engine>,
    pub bridge_port: Arc<std::sync::Mutex<Option<u16>>>,
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let engine = Engine::boot(app.handle().clone())
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
            let bridge_port = Arc::new(std::sync::Mutex::new(None));
            app.manage(AppState { engine: engine.clone(), bridge_port: bridge_port.clone() });
            // Start the localhost bridge for the browser extension.
            let bridge_engine = engine.clone();
            tauri::async_runtime::spawn(async move {
                bridge::start(bridge_engine, bridge_port).await;
            });

            // Build system tray icon so closing the window keeps Wisp active.
            let show_item = MenuItem::with_id(app, "show", "Open Wisp", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit Wisp", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_item, &quit_item])?;

            let tray_engine = engine.clone();
            let mut tray_builder = TrayIconBuilder::with_id("wisp-tray")
                .tooltip("Wisp — Download Manager")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(move |app, event| match event.id.as_ref() {
                    "show" => tray_engine.bring_to_front(),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event({
                    let click_engine = engine.clone();
                    move |_tray, event| {
                        if let TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } = event
                        {
                            click_engine.bring_to_front();
                        }
                    }
                });
            if let Some(icon) = app.default_window_icon().cloned() {
                tray_builder = tray_builder.icon(icon);
            }
            let _ = tray_builder.build(app)?;

            // When launched at Windows login (`--minimized`), stay tucked in the tray.
            if std::env::args().any(|a| a == "--minimized") {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.hide();
                }
            }

            // On first run of a release build, register Windows startup automatically
            // while respecting the user's Settings toggle from then on.
            #[cfg(not(debug_assertions))]
            {
                if !engine.settings().autostart_initialized {
                    let _ = commands::set_autostart_enabled(true);
                    engine.mark_autostart_initialized();
                }
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_downloads,
            commands::add_download,
            commands::pause_download,
            commands::resume_download,
            commands::retry_download,
            commands::remove_download,
            commands::clear_completed,
            commands::get_settings,
            commands::save_settings,
            commands::pick_folder,
            commands::open_download,
            commands::reveal_download,
            commands::open_downloads_folder,
            commands::get_bridge_port,
            commands::get_autostart,
            commands::set_autostart,
        ])
        .run(tauri::generate_context!())
        .expect("wisp failed to start");
}
