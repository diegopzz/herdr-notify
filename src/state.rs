//! Small on-disk state: the pane a notification last pointed at, and the pid
//! of the running watcher.
//!
//! Both live in `HERDR_PLUGIN_STATE_DIR` when herdr provides it, so an
//! installed plugin keeps its runtime state where herdr expects — the plugin
//! *root* is a managed checkout and gets replaced on update, which would throw
//! this away on every reinstall.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Where the last-notified pane and the pidfile live.
pub fn state_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("HERDR_PLUGIN_STATE_DIR") {
        return PathBuf::from(d);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/root"));
    home.join(".local/state/herdr-notify")
}

/// The pane a notification last pointed at.
///
/// A toast now carries its own target (see `protocol.rs`), so a click goes
/// straight to the pane it was about. This is still kept for two cases the URI
/// cannot cover: a bare `herdr-notify focus` with no argument, and a click that
/// arrives with an unparseable URI, where landing on the last notification beats
/// an error the user will never see.
///
/// The earlier note here said a Windows toast could not carry a click back into
/// WSL without a registered AppUserModelID and a COM activator. That is true of
/// `activationType="foreground"` only; `protocol` activation goes through
/// ShellExecute and needs nothing but a URI scheme in HKCU.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LastNotified {
    pub pane_id: String,
    pub workspace_id: Option<String>,
    /// Kept for the message `focus` prints, so it can say where it sent you.
    pub title: String,
    pub unix_ms: u128,
}

fn last_path() -> PathBuf {
    state_dir().join("last.json")
}

pub fn save_last(entry: &LastNotified) {
    let dir = state_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    // Write-then-rename: `focus` may read this at any moment, and a torn file
    // would make the jump fail exactly when a notification just fired.
    let tmp = dir.join("last.json.tmp");
    let Ok(json) = serde_json::to_string(entry) else { return };
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::rename(&tmp, last_path());
    }
}

pub fn load_last() -> Option<LastNotified> {
    let text = std::fs::read_to_string(last_path()).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

// ---- pidfile -------------------------------------------------------------

fn pid_path() -> PathBuf {
    state_dir().join("watch.pid")
}

pub fn write_pid() {
    let dir = state_dir();
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(pid_path(), std::process::id().to_string());
    }
}

/// The pid of a *live* watcher, or None.
///
/// A pidfile alone is a lie after a hard kill or a reboot: the number stays and
/// the process is gone, so `start` would refuse forever. Check the process is
/// actually there, and that it is actually ours — pids are reused.
pub fn running_pid() -> Option<u32> {
    let pid: u32 = std::fs::read_to_string(pid_path()).ok()?.trim().parse().ok()?;
    let cmdline = std::fs::read_to_string(format!("/proc/{pid}/cmdline")).ok()?;
    cmdline.contains("herdr-notify").then_some(pid)
}

pub fn clear_pid() {
    let _ = std::fs::remove_file(pid_path());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_dir_prefers_the_directory_herdr_hands_us() {
        // The plugin root is a managed checkout replaced on every update, so
        // runtime state must not live there.
        std::env::set_var("HERDR_PLUGIN_STATE_DIR", "/tmp/hn-state-test");
        assert_eq!(state_dir(), PathBuf::from("/tmp/hn-state-test"));
        std::env::remove_var("HERDR_PLUGIN_STATE_DIR");
    }

    #[test]
    fn last_notified_round_trips() {
        let e = LastNotified {
            pane_id: "w7A:p6".into(),
            workspace_id: Some("w7A".into()),
            title: "claude needs your input — macbook".into(),
            unix_ms: 1_700_000_000_000,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert_eq!(serde_json::from_str::<LastNotified>(&json).unwrap(), e);
    }

    #[test]
    fn a_stale_pidfile_does_not_report_a_running_watcher() {
        std::env::set_var("HERDR_PLUGIN_STATE_DIR", "/tmp/hn-pid-test");
        std::fs::create_dir_all("/tmp/hn-pid-test").unwrap();
        // pid 1 exists but is not us — the identity check is what stops a
        // recycled pid from being mistaken for a live watcher.
        std::fs::write("/tmp/hn-pid-test/watch.pid", "1").unwrap();
        assert_eq!(running_pid(), None);
        std::fs::write("/tmp/hn-pid-test/watch.pid", "999999999").unwrap();
        assert_eq!(running_pid(), None, "a pid with no /proc entry is not running");
        std::env::remove_var("HERDR_PLUGIN_STATE_DIR");
    }
}
