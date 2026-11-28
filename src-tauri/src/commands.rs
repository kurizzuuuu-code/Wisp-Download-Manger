use crate::model::{Download, Settings};
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use crate::AppState;

#[tauri::command]
pub async fn list_downloads(state: State<'_, AppState>) -> Result<Vec<Download>, String> {
    Ok(state.engine.list().await)
}

#[tauri::command]
pub async fn add_download(
    state: State<'_, AppState>,
    url: String,
    folder: Option<String>,
    connections: Option<u32>,
) -> Result<Download, String> {
    state.engine.add(&url, folder, connections).await
}

#[tauri::command]
pub async fn pause_download(state: State<'_, AppState>, id: String) -> Result<(), String> {
    state.engine.pause(&id).await
}

#[tauri::command]
pub async fn resume_download(state: State<'_, AppState>, id: String) -> Result<(), String> {
    state.engine.resume(&id).await
}

#[tauri::command]
pub async fn retry_download(state: State<'_, AppState>, id: String) -> Result<(), String> {
    state.engine.retry(&id).await
}

#[tauri::command]
pub async fn remove_download(state: State<'_, AppState>, id: String) -> Result<(), String> {
    state.engine.remove(&id).await
}

#[tauri::command]
pub async fn clear_completed(state: State<'_, AppState>) -> Result<(), String> {
    state.engine.clear_completed().await
}

#[tauri::command]
pub async fn get_settings(state: State<'_, AppState>) -> Result<Settings, String> {
    Ok(state.engine.settings())
}

#[tauri::command]
pub async fn save_settings(
    state: State<'_, AppState>,
    settings: Settings,
) -> Result<Settings, String> {
    state.engine.save_settings(settings).await
}

#[tauri::command]
pub async fn pick_folder(app: AppHandle, start: Option<String>) -> Result<Option<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut dialog = app.dialog().file();
    if let Some(folder) = start.filter(|value| !value.trim().is_empty()) {
        dialog = dialog.set_directory(std::path::PathBuf::from(folder));
    }
    dialog.pick_folder(move |path| {
        let _ = tx.send(path);
    });

    match rx.await {
        Ok(Some(path)) => {
            let path = path.into_path().map_err(|e| e.to_string())?;
            Ok(Some(path.to_string_lossy().to_string()))
        }
        _ => Ok(None),
    }
}

#[tauri::command]
pub async fn open_download(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    let path = state.engine.file_path(&id).await?;
    app.opener()
        .open_path(path.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| format!("could not open that file: {e}"))
}

#[tauri::command]
pub async fn reveal_download(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    let path = state.engine.file_path(&id).await?;
    app.opener()
        .reveal_item_in_dir(path)
        .map_err(|e| format!("could not open that folder: {e}"))
}

#[tauri::command]
pub async fn open_downloads_folder(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let folder = state.engine.downloads_folder().await;
    app.opener()
        .open_path(folder.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| format!("could not open the downloads folder: {e}"))
}

#[tauri::command]
pub fn get_bridge_port(state: State<'_, AppState>) -> Option<u16> {
    state.bridge_port.lock().ok().and_then(|g| *g)
}

#[cfg(target_os = "windows")]
pub fn is_autostart_enabled() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let Ok(run) = hkcu.open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Run") else {
        return false;
    };
    run.get_value::<String, _>("Wisp").is_ok()
}

#[cfg(not(target_os = "windows"))]
pub fn is_autostart_enabled() -> bool {
    false
}

#[cfg(target_os = "windows")]
pub fn set_autostart_enabled(enabled: bool) -> Result<bool, String> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (run, _) = hkcu
        .create_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Run")
        .map_err(|e| format!("could not open Windows Run registry key: {e}"))?;
    if enabled {
        let exe = std::env::current_exe()
            .map_err(|e| format!("could not locate Wisp executable: {e}"))?;
        let cmd = format!("\"{}\" --minimized", exe.display());
        run.set_value("Wisp", &cmd)
            .map_err(|e| format!("could not enable Windows startup: {e}"))?;
        Ok(true)
    } else {
        let key_ro = hkcu.open_subkey_with_flags(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
            KEY_SET_VALUE,
        );
        if let Ok(k) = key_ro {
            let _ = k.delete_value("Wisp");
        } else {
            let _ = run.delete_value("Wisp");
        }
        Ok(false)
    }
}

#[cfg(not(target_os = "windows"))]
pub fn set_autostart_enabled(_enabled: bool) -> Result<bool, String> {
    Ok(false)
}

#[tauri::command]
pub fn get_autostart() -> bool {
    is_autostart_enabled()
}

#[tauri::command]
pub fn set_autostart(enabled: bool) -> Result<bool, String> {
    set_autostart_enabled(enabled)
}
