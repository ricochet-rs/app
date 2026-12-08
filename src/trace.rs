//! Temporary trace of how the window switches between the settings and the web UI, appended to the app log.

use std::io::Write as _;

pub fn trace(message: impl AsRef<str>) {
    let paths = crate::paths::Paths::new();
    let _ = std::fs::create_dir_all(&paths.app_support);
    if let Ok(mut log) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&paths.app_log)
    {
        let _ = writeln!(
            log,
            "{} TRACE {}",
            chrono::Utc::now().to_rfc3339(),
            message.as_ref()
        );
    }
}
