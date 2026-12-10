//! Updating the app from its GitHub releases.
//!
//! Each release carries a small file per platform (latest-windows-x86_64.json,
//! latest-darwin-aarch64.json) naming the new version and its signed update
//! file. The app checks the newest published release for its platform's file;
//! drafts are never seen. Every update file is signed with the project's
//! update key, and the app refuses one whose signature doesn't match the
//! public key built into it (tauri.conf.json, plugins.updater.pubkey).

use serde::Serialize;
use tauri::AppHandle;
use tauri_plugin_updater::UpdaterExt;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Available {
    pub version: String,
    pub current: String,
    pub notes: String,
}

async fn find(app: &AppHandle) -> Result<Option<tauri_plugin_updater::Update>, String> {
    let updater = app.updater().map_err(|e| format!("Couldn't check for updates: {e}"))?;
    updater.check().await.map_err(|e| format!("Couldn't check for updates: {e}"))
}

/// The newer version, if there is one.
#[tauri::command]
pub async fn check_update(app: AppHandle) -> Result<Option<Available>, String> {
    Ok(find(&app).await?.map(|u| Available { version: u.version.clone(), current: u.current_version.clone(), notes: u.body.clone().unwrap_or_default() }))
}

/// Download the newer version, check its signature, install it and restart.
/// On Windows the installer closes the app itself and opens the new one.
#[tauri::command]
pub async fn install_update(app: AppHandle) -> Result<(), String> {
    let update = find(&app).await?.ok_or("Board is already up to date.")?;
    update.download_and_install(|_, _| {}, || {}).await.map_err(|e| format!("The update didn't install: {e}"))?;
    app.restart();
}
