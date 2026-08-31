//! Making a notification clickable.
//!
//! The toast has to carry enough to find the pane again, and the click has to
//! get back into WSL. Both are solved the same way: a URI.
//!
//! An earlier note in this crate said a Windows toast "cannot carry a click
//! action back into WSL — that needs a registered AppUserModelID and a COM
//! activator". That is true only of `activationType="foreground"`, which
//! activates the *app* in-process. `activationType="protocol"` instead hands
//! the `launch` string to `ShellExecute`, so any registered URI scheme works —
//! and a scheme can be registered by writing two HKCU keys, which needs no
//! MSIX identity, no COM server, and no admin rights. The handler is then free
//! to be `wsl.exe`, which is how the click gets home.
//!
//! The URI names the pane explicitly rather than meaning "the last one", so a
//! toast that has sat in the Action Center for ten minutes still goes where it
//! said it would.

/// The scheme we register. Hyphenated to match the binary and to stay clear of
/// anything herdr itself might want.
pub const SCHEME: &str = "herdr-notify";

/// Percent-encode everything that is not unreserved.
///
/// herdr ids are `[A-Za-z0-9:]`-ish today, but they are opaque strings from
/// another process and this one ends up inside a registry command line, so it
/// is encoded rather than trusted.
fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn dec(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `herdr-notify:focus?pane=<id>&ws=<id>`
pub fn focus_uri(pane_id: &str, workspace_id: Option<&str>) -> String {
    let mut u = format!("{SCHEME}:focus?pane={}", enc(pane_id));
    if let Some(ws) = workspace_id {
        u.push_str(&format!("&ws={}", enc(ws)));
    }
    u
}

/// What a click asked for. `None` for anything we do not recognise — a URI
/// arrives from the shell, so it is input, not a promise.
#[derive(Debug, Clone, PartialEq)]
pub struct FocusTarget {
    pub pane_id: String,
    pub workspace_id: Option<String>,
}

pub fn parse_focus_uri(uri: &str) -> Option<FocusTarget> {
    // Windows hands the handler the URI with a trailing slash sometimes, and
    // always with whatever quoting the shell applied stripped by the caller.
    let rest = uri.strip_prefix(&format!("{SCHEME}:"))?;
    let rest = rest.trim_start_matches('/');
    let (action, query) = rest.split_once('?')?;
    if action != "focus" {
        return None;
    }
    let mut pane = None;
    let mut ws = None;
    for pair in query.split('&') {
        match pair.split_once('=') {
            Some(("pane", v)) => pane = Some(dec(v)),
            Some(("ws", v)) => ws = Some(dec(v)),
            _ => {}
        }
    }
    let pane_id = pane.filter(|p| !p.is_empty())?;
    Some(FocusTarget { pane_id, workspace_id: ws.filter(|w| !w.is_empty()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_uri_round_trips_through_the_shell_shape() {
        let u = focus_uri("w6J:p7", Some("w6J"));
        assert_eq!(u, "herdr-notify:focus?pane=w6J%3Ap7&ws=w6J");
        let t = parse_focus_uri(&u).unwrap();
        assert_eq!(t.pane_id, "w6J:p7");
        assert_eq!(t.workspace_id.as_deref(), Some("w6J"));
    }

    #[test]
    fn a_workspace_is_optional() {
        let t = parse_focus_uri(&focus_uri("p1", None)).unwrap();
        assert_eq!(t.pane_id, "p1");
        assert!(t.workspace_id.is_none());
    }

    #[test]
    fn windows_may_add_slashes_after_the_colon() {
        assert!(parse_focus_uri("herdr-notify://focus?pane=p1").is_some());
    }

    #[test]
    fn anything_unrecognised_is_none_rather_than_a_guess() {
        assert!(parse_focus_uri("herdr-notify:quit?pane=p1").is_none());
        assert!(parse_focus_uri("other:focus?pane=p1").is_none());
        assert!(parse_focus_uri("herdr-notify:focus").is_none());
        // an empty pane is not a target, it is a malformed one
        assert!(parse_focus_uri("herdr-notify:focus?pane=").is_none());
    }

    #[test]
    fn a_hostile_id_cannot_escape_the_query() {
        let u = focus_uri("a&ws=evil b\"c", None);
        assert!(!u.contains(' ') && !u.contains('"'));
        assert_eq!(parse_focus_uri(&u).unwrap().pane_id, "a&ws=evil b\"c");
    }
}
