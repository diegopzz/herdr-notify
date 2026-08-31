//! Getting a notification to the human.
//!
//! This is the whole reason the project exists. herdr's own delivery runs
//! inside the herdr *server* process, which on a headless box has no desktop
//! to talk to — and it fails **silently**, returning `Ok(false)` rather than an
//! error, so a configured notification that never appears looks like nothing
//! is wrong. Measured on WSL 2026-08-30:
//!
//!   * `delivery = "system"` → `platform/linux.rs` returns `Ok(false)` when
//!     both DISPLAY and WAYLAND_DISPLAY are unset. Under systemd they are.
//!     Setting them does not help either: WSL has no notification daemon at
//!     all (`notify-send` → "org.freedesktop.Notifications was not provided
//!     by any .service files").
//!   * `delivery = "terminal"` → `detect_backend()` reads TERM_PROGRAM from
//!     the *server* process, which under systemd has no TERM at all; and the
//!     server's stdout goes to the journal, not to anyone's terminal.
//!
//! So we deliver out-of-process instead, from a normal child process that can
//! reach whatever the host actually has.

use std::time::Duration;

use crate::exec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// WSL: hand the toast to Windows through powershell.exe. Verified working
    /// on 2026-08-30 where every in-WSL path is a dead end.
    WindowsFromWsl,
    /// macOS.
    MacOsScript,
    /// A real Linux desktop with a notification daemon.
    NotifySend,
    /// Nothing on this host can show a notification.
    None,
}

/// Pick a delivery path. WSL is checked first and explicitly: it looks like
/// Linux to every other probe, and every native Linux path on it fails.
pub fn detect() -> Backend {
    if is_wsl() && powershell_bin().is_some() {
        return Backend::WindowsFromWsl;
    }
    if cfg!(target_os = "macos") && exec::have("osascript") {
        return Backend::MacOsScript;
    }
    let has_display =
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
    if has_display && exec::have("notify-send") {
        return Backend::NotifySend;
    }
    Backend::None
}

/// Find powershell.exe. PATH first, then the fixed Windows location.
///
/// The fallback is load-bearing, not defensive: this is meant to run as a
/// systemd user service, and systemd hands it a minimal PATH with none of the
/// /mnt/c interop entries a login shell has. Relying on PATH alone would make
/// the service silently backend-less on the exact machine it was built for,
/// while working perfectly when tested by hand.
pub fn powershell_bin() -> Option<String> {
    if exec::have("powershell.exe") {
        return Some("powershell.exe".into());
    }
    let fixed = "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe";
    std::path::Path::new(fixed).exists().then(|| fixed.to_string())
}

fn is_wsl() -> bool {
    if std::env::var_os("WSL_DISTRO_NAME").is_some() || std::env::var_os("WSL_INTEROP").is_some() {
        return true;
    }
    // The env vars are absent under systemd, which is exactly where this runs,
    // so fall back to the kernel string — that one is always there.
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.to_lowercase().contains("microsoft"))
        .unwrap_or(false)
}

/// Toast text is interpolated into a PowerShell string literal, so a title
/// containing a quote (an agent's window title is arbitrary text) would
/// otherwise end the literal and change the command. Escape, and cap the
/// length so a runaway title cannot build a huge argv.
fn ps_escape(s: &str) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).take(180).collect();
    s.replace('\'', "''")
}

fn applescript_escape(s: &str) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).take(180).collect();
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// XML-escape. The toast payload is now real XML we build ourselves (a
/// `ToastGeneric` binding, because only that form carries a `launch`), where
/// the old `ToastText02` template let WinRT create the text nodes for us and
/// did the escaping on our behalf.
fn xml_escape(s: &str) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).take(180).collect();
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Show one notification. Returns Ok(false) when this host has no way to show
/// one — the caller reports that once, loudly, instead of pretending it worked.
///
/// `launch` is a URI to open when the toast is clicked (see [`crate::protocol`]).
/// Where a backend cannot carry one the notification is still shown, just
/// informational — a missing click is worth far less than a missing toast.
pub fn show(backend: Backend, title: &str, body: &str, launch: Option<&str>) -> Result<bool, String> {
    let timeout = Duration::from_secs(20);
    match backend {
        Backend::None => Ok(false),
        Backend::WindowsFromWsl => {
            // WinRT toast. The AppUserModelID is PowerShell's own, which is
            // registered on every Windows install — using an unregistered id
            // makes Show() succeed and display nothing.
            //
            // `activationType="protocol"` is what makes the toast clickable
            // from here: it hands `launch` to ShellExecute rather than trying
            // to activate this process, so no COM activator and no packaged
            // app identity are needed. The scheme is registered by
            // `herdr-notify register-protocol`.
            let launch_attr = match launch {
                Some(u) => format!(" launch=\"{}\" activationType=\"protocol\"", xml_escape(u)),
                None => String::new(),
            };
            let xml = format!(
                "<toast{}><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
                launch_attr,
                xml_escape(title),
                xml_escape(body)
            );
            let script = format!(
                "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType=WindowsRuntime] | Out-Null; \
                 [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom, ContentType=WindowsRuntime] | Out-Null; \
                 $x=New-Object Windows.Data.Xml.Dom.XmlDocument; \
                 $x.LoadXml('{}'); \
                 [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}}\\WindowsPowerShell\\v1.0\\powershell.exe').Show([Windows.UI.Notifications.ToastNotification]::new($x))",
                ps_escape(&xml)
            );
            let bin = powershell_bin().ok_or("powershell.exe not found")?;
            let out = exec::run(&bin, &["-NoProfile", "-Command", &script], timeout)
                .map_err(|e| format!("{bin}: {e}"))?;
            Ok(out.ok())
        }
        Backend::MacOsScript => {
            // `display notification` has no click action at all, so when a
            // launch is wanted and terminal-notifier is installed we use that
            // instead — its -execute runs a command on click. osascript stays
            // the fallback, because a notification with no click still beats
            // no notification.
            if let (Some(uri), true) = (launch, exec::have("terminal-notifier")) {
                let out = exec::run(
                    "terminal-notifier",
                    &["-title", title, "-message", body, "-execute", &open_cmd(uri)],
                    timeout,
                )
                .map_err(|e| format!("terminal-notifier: {e}"))?;
                if out.ok() {
                    return Ok(true);
                }
            }
            let script = format!(
                "display notification \"{}\" with title \"{}\"",
                applescript_escape(body),
                applescript_escape(title)
            );
            let out = exec::run("osascript", &["-e", &script], timeout)
                .map_err(|e| format!("osascript: {e}"))?;
            Ok(out.ok())
        }
        Backend::NotifySend => {
            // notify-send can carry an action, but only by blocking on
            // --wait until the user clicks or the toast expires. The watcher
            // must not block, so the click is handled by a detached child.
            if let Some(uri) = launch {
                if exec::spawn_detached(
                    "sh",
                    &[
                        "-c",
                        &format!(
                            "a=$(notify-send --wait --action=default=Focus -- {} {} 2>/dev/null); \
                             [ \"$a\" = default ] && exec {}",
                            sh_quote(title),
                            sh_quote(body),
                            open_cmd(uri)
                        ),
                    ],
                )
                .is_ok()
                {
                    return Ok(true);
                }
            }
            let out = exec::run("notify-send", &["--", title, body], timeout)
                .map_err(|e| format!("notify-send: {e}"))?;
            Ok(out.ok())
        }
    }
}

/// The command a click should run: this binary, told exactly where to go.
///
/// `current_exe` rather than a name on PATH — the plugin root is a managed
/// checkout that herdr replaces on update, and the installed binary is not
/// necessarily the one a PATH lookup would find.
fn open_cmd(uri: &str) -> String {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "herdr-notify".into());
    format!("{} handle-uri {}", sh_quote(&exe), sh_quote(uri))
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

impl std::fmt::Display for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Backend::WindowsFromWsl => "windows toast via powershell.exe (WSL)",
            Backend::MacOsScript => "macOS notification via osascript",
            Backend::NotifySend => "notify-send",
            Backend::None => "none available",
        };
        f.write_str(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quote_in_a_title_cannot_escape_the_powershell_literal() {
        // An agent's pane title is arbitrary text from the remote machine.
        assert_eq!(ps_escape("it's fine"), "it''s fine");
        assert_eq!(ps_escape("'; calc.exe #"), "''; calc.exe #");
    }

    #[test]
    fn control_characters_are_stripped_and_length_is_capped() {
        assert_eq!(ps_escape("a\nb\tc"), "abc");
        assert_eq!(ps_escape(&"x".repeat(500)).len(), 180);
    }

    #[test]
    fn applescript_escaping_handles_quotes_and_backslashes() {
        assert_eq!(applescript_escape(r#"say "hi""#), r#"say \"hi\""#);
        assert_eq!(applescript_escape(r"back\slash"), r"back\\slash");
    }

    #[test]
    fn no_backend_reports_false_rather_than_claiming_success() {
        assert_eq!(show(Backend::None, "t", "b", None).unwrap(), false);
    }
}
