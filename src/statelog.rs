//! Test instrumentation: with `AVOSKA_STATE_LOG=1` every state change is one JSON line on
//! standard output. It carries identifiers, states and counts, never names, paths or keys.

use serde_json::Value;
use std::io::Write;
use std::sync::LazyLock;

static ENABLED: LazyLock<bool> =
    LazyLock::new(|| std::env::var_os("AVOSKA_STATE_LOG").is_some_and(|value| value == "1"));

/// `fields` is only evaluated when the log is on.
pub fn log(event: &str, fields: impl FnOnce() -> Value) {
    if !*ENABLED {
        return;
    }
    let mut line = fields();
    line["event"] = event.into();
    let since_epoch = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    line["time_ms"] = (since_epoch.unwrap_or_default().as_millis() as u64).into();
    // A closed pipe is no reason to stop the application.
    let _ = writeln!(std::io::stdout().lock(), "{line}");
}
