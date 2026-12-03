//! `play_test_phrase`: the Setup screen speaks the test phrase on the default
//! headphones (TASK-289).

#[cfg(not(feature = "demo-data"))]
use tauri::{AppHandle, Manager};

use crate::ipc::{IpcResult, TestPhrase};
use crate::session::test_phrase::voice_failed;
#[cfg(not(feature = "demo-data"))]
use crate::session::Session;

/// Runs on a blocking thread: the load, the device list and the open are slow.
#[cfg(not(feature = "demo-data"))]
#[tauri::command]
pub async fn play_test_phrase(app: AppHandle) -> IpcResult<TestPhrase> {
    tauri::async_runtime::spawn_blocking(move || app.state::<Session>().play_test())
        .await
        // The play panicked and freed its slot on the way out.
        .unwrap_or_else(|_| Err(voice_failed()))
}

/// A `demo-data` build has no voice: the play is refused.
#[cfg(feature = "demo-data")]
#[tauri::command]
pub async fn play_test_phrase() -> IpcResult<TestPhrase> {
    Err(voice_failed())
}
