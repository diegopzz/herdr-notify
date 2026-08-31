//! The watch loop: herdr agent-state transitions in, notifications out.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

use crate::api::{self, Client, Snapshot};
use crate::notify::{self, Backend};
use crate::state;

/// Which transitions are worth interrupting a human for.
///
/// Deliberately the same two herdr itself notifies on, and no more. A tool
/// that fires on every state change gets muted within a day, and then it is
/// worth nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The agent is waiting on you. This is the one that actually costs time.
    NeedsAttention,
    /// It was working and now it is not — the task finished.
    Finished,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::NeedsAttention => "needs your input",
            Kind::Finished => "finished",
        }
    }
}

/// Classify a transition. Returns None for everything we deliberately ignore.
///
/// `unknown` is treated as "no information", never as a state change: herdr
/// reports it while detection is still settling, and letting it participate
/// produces a burst of finished/blocked pairs every time a pane redraws.
pub fn classify(previous: Option<&str>, current: &str) -> Option<Kind> {
    let prev = previous.unwrap_or("unknown");
    if prev == current || current == "unknown" || prev == "unknown" {
        return None;
    }
    match current {
        "blocked" => Some(Kind::NeedsAttention),
        "idle" | "done" if prev == "working" => Some(Kind::Finished),
        _ => None,
    }
}

/// Read the mirror's host list. Sharing that file means a machine you already
/// mirror is automatically a machine we can attribute a notification to.
pub fn load_mirror_hosts() -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return out };
    for candidate in [".config/herdr-notify/hosts.toml", ".config/herdr-mirror/hosts.toml"] {
        let path = home.join(candidate);
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let Ok(v) = toml::from_str::<toml::Value>(&text) else { continue };
        if let Some(hosts) = v.get("hosts").and_then(|h| h.as_table()) {
            out.extend(hosts.keys().cloned());
            // a host may be keyed by name but reached under a different alias
            for entry in hosts.values() {
                if let Some(t) = entry.get("target").and_then(|t| t.as_str()) {
                    out.insert(t.to_string());
                }
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

/// Split a mirrored workspace label ("macbook: Rizr") into host and name.
///
/// herdr-mirror prefixes every mirrored workspace with its host, so this is
/// how a notification can say *which machine* wants you — the single most
/// useful word in the message when agents run on four boxes.
///
/// The prefix is matched against the known host list rather than by shape.
/// Guessing from shape alone is wrong in a way you would actually hit: a
/// perfectly ordinary local workspace named "fix: the thing" would otherwise
/// be reported as living on a machine called "fix".
pub fn split_host<'a>(label: &'a str, hosts: &BTreeSet<String>) -> (Option<&'a str>, &'a str) {
    match label.split_once(": ") {
        Some((host, name)) if hosts.contains(host) => (Some(host), name),
        _ => (None, label),
    }
}

pub struct Watcher {
    backend: Backend,
    /// Last status we acted on, per pane.
    last: BTreeMap<String, String>,
    hosts: BTreeSet<String>,
    /// Notify only about panes on other machines.
    remote_only: bool,
    pub delivered: u64,
    pub suppressed: u64,
}

impl Watcher {
    pub fn new(backend: Backend, hosts: BTreeSet<String>, remote_only: bool) -> Self {
        Watcher {
            backend,
            last: BTreeMap::new(),
            hosts,
            remote_only,
            delivered: 0,
            suppressed: 0,
        }
    }

    /// Seed from the current snapshot without notifying.
    ///
    /// Without this, starting the watcher would immediately fire for every
    /// agent already sitting blocked — six toasts at once for things you
    /// already know about. Startup is not news.
    pub fn prime(&mut self, snap: &Snapshot) {
        for (pane, status) in &snap.pane_status {
            self.last.insert(pane.clone(), status.clone());
        }
    }

    /// Handle one `pane_agent_status_changed` event. Returns the message it
    /// delivered, if any — returned rather than only logged so tests can
    /// assert on the decision without a desktop.
    pub fn on_status(&mut self, data: &Value, snap: &Snapshot) -> Option<(String, String)> {
        let pane = data.get("pane_id").and_then(Value::as_str)?;
        let status = data.get("agent_status").and_then(Value::as_str)?;
        let previous = self.last.get(pane).cloned();
        self.last.insert(pane.to_string(), status.to_string());

        let kind = classify(previous.as_deref(), status)?;

        // You are looking straight at it; a toast about the pane under your
        // cursor is noise.
        if snap.focused_pane.as_deref() == Some(pane) {
            self.suppressed += 1;
            return None;
        }

        let ws = snap.pane_workspace.get(pane);
        let label = ws.and_then(|w| snap.workspace_label.get(w)).map(String::as_str).unwrap_or("");
        let (host, name) = split_host(label, &self.hosts);

        if self.remote_only && host.is_none() {
            self.suppressed += 1;
            return None;
        }

        let agent = data
            .get("display_agent")
            .and_then(Value::as_str)
            .or_else(|| data.get("agent").and_then(Value::as_str))
            .or_else(|| snap.pane_agent.get(pane).map(String::as_str))
            .unwrap_or("agent");

        let title = match host {
            Some(h) => format!("{agent} {} — {h}", kind.label()),
            None => format!("{agent} {}", kind.label()),
        };
        // The pane title says what the agent is actually doing ("paywall design
        // artifacts"); the workspace name only says where it lives. Prefer the
        // former, fall back to the latter.
        let what = data
            .get("title")
            .and_then(Value::as_str)
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(name);
        let body = if what.is_empty() { pane.to_string() } else { format!("{what}  ({pane})") };

        // Record it before delivering: `focus` must work even if the toast
        // itself fails, and a failed toast is exactly when you most want to
        // find the pane it was about.
        state::save_last(&state::LastNotified {
            pane_id: pane.to_string(),
            workspace_id: ws.cloned(),
            title: title.clone(),
            unix_ms: state::now_ms(),
        });

        let uri = crate::protocol::focus_uri(pane, ws.map(String::as_str));
        match notify::show(self.backend, &title, &body, Some(&uri)) {
            Ok(true) => self.delivered += 1,
            Ok(false) => eprintln!("herdr-notify: no delivery backend available; dropped: {title}"),
            Err(e) => eprintln!("herdr-notify: delivery failed: {e}"),
        }
        Some((title, body))
    }
}

/// Run until the process is killed. A dropped event stream is expected (herdr
/// restarts, live handoffs), so reconnect rather than exit — a watcher that
/// dies on the first blip is one you stop trusting.
pub fn run(client: Client, backend: Backend, remote_only: bool, verbose: bool) -> i32 {
    state::write_pid();
    let mut watcher = Watcher::new(backend, load_mirror_hosts(), remote_only);
    let mut primed = false;
    let mut backoff = 1u64;

    loop {
        let snap = match api::snapshot(&client) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("herdr-notify: {e}; retrying in {backoff}s");
                std::thread::sleep(Duration::from_secs(backoff));
                backoff = (backoff * 2).min(30);
                continue;
            }
        };
        if !primed {
            watcher.prime(&snap);
            primed = true;
            if verbose {
                eprintln!(
                    "herdr-notify: watching {} panes, delivery = {backend}",
                    snap.pane_status.len()
                );
            }
        }

        let pane_ids: Vec<String> = snap.pane_workspace.keys().cloned().collect();
        let stream = match client.subscribe(api::subscription_list(&pane_ids)) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("herdr-notify: {e}; retrying in {backoff}s");
                std::thread::sleep(Duration::from_secs(backoff));
                backoff = (backoff * 2).min(30);
                continue;
            }
        };
        backoff = 1;

        let mut snap = snap;
        for ev in stream {
            let raw = ev.get("event").and_then(Value::as_str).unwrap_or("");
            // MEASURED 2026-08-30: the wire format is dotted
            // (`pane.agent_status_changed`). herdr-mirror matches the
            // underscored form because its own client rewrites the name, so
            // copying that match silently matched nothing here -- the watcher
            // started, subscribed, and then ignored every event it received.
            // Accept both spellings.
            let name = raw.replace('.', "_");
            let data = ev.get("data").cloned().unwrap_or(Value::Null);
            match name.as_str() {
                "pane_agent_status_changed" => {
                    if let Some((title, body)) = watcher.on_status(&data, &snap) {
                        if verbose {
                            eprintln!("herdr-notify: {title} | {body}");
                        }
                    }
                }
                // Structure changed: the pane set moved, so both the
                // attribution map and the per-pane subscriptions are stale.
                "pane_created" | "pane_closed" | "workspace_created" | "workspace_closed"
                | "workspace_renamed" => {
                    if let Ok(fresh) = api::snapshot(&client) {
                        snap = fresh;
                    }
                    break;
                }
                _ => {}
            }
        }
        if verbose {
            eprintln!("herdr-notify: event stream ended, resubscribing");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hosts() -> BTreeSet<String> {
        ["macbook", "ts-ubuntu", "portatil"].iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn blocked_is_the_transition_that_matters() {
        assert_eq!(classify(Some("working"), "blocked"), Some(Kind::NeedsAttention));
        assert_eq!(classify(Some("idle"), "blocked"), Some(Kind::NeedsAttention));
    }

    #[test]
    fn finishing_means_working_then_not() {
        assert_eq!(classify(Some("working"), "idle"), Some(Kind::Finished));
        // idle -> idle is not a completion, it is a redraw
        assert_eq!(classify(Some("idle"), "idle"), None);
    }

    #[test]
    fn unknown_never_produces_a_notification() {
        // herdr reports `unknown` while detection settles. Treating it as a
        // state would fire a finished/blocked pair on every pane redraw.
        assert_eq!(classify(Some("unknown"), "idle"), None);
        assert_eq!(classify(Some("working"), "unknown"), None);
        assert_eq!(classify(None, "blocked"), None);
    }

    #[test]
    fn host_comes_from_the_known_host_list_not_from_the_shape() {
        let h = hosts();
        assert_eq!(split_host("macbook: Rizr", &h), (Some("macbook"), "Rizr"));
        assert_eq!(split_host("ts-ubuntu: api", &h), (Some("ts-ubuntu"), "api"));
        assert_eq!(split_host("scrp", &h), (None, "scrp"));
        // The case that makes shape-matching wrong: an ordinary local
        // workspace named like a commit subject is NOT a machine called "fix".
        assert_eq!(split_host("fix: the thing", &h), (None, "fix: the thing"));
    }

    fn snap() -> Snapshot {
        let mut s = Snapshot::default();
        s.pane_workspace.insert("w7A:p6".into(), "w7A".into());
        s.workspace_label.insert("w7A".into(), "macbook: Rizr".into());
        s.pane_workspace.insert("w62:p1".into(), "w62".into());
        s.workspace_label.insert("w62".into(), "scrp".into());
        s
    }

    fn watcher(remote_only: bool) -> Watcher {
        Watcher::new(Backend::None, hosts(), remote_only)
    }

    #[test]
    fn a_remote_agent_blocking_names_its_host() {
        let mut w = watcher(false);
        w.last.insert("w7A:p6".into(), "working".into());
        let ev = json!({"pane_id":"w7A:p6","agent_status":"blocked","display_agent":"claude"});
        let (title, body) = w.on_status(&ev, &snap()).expect("should notify");
        assert_eq!(title, "claude needs your input — macbook");
        assert!(body.contains("Rizr"), "falls back to the workspace name: {body}");

        // With a pane title present, that wins: it says what the agent is on.
        w.last.insert("w7A:p6".into(), "working".into());
        let ev = json!({"pane_id":"w7A:p6","agent_status":"blocked","display_agent":"claude",
                        "title":"paywall design artifacts"});
        let (_, body) = w.on_status(&ev, &snap()).expect("should notify");
        assert!(body.starts_with("paywall design artifacts"), "{body}");
    }

    #[test]
    fn priming_means_startup_does_not_announce_the_backlog() {
        let mut w = watcher(false);
        let mut s = snap();
        s.pane_status.insert("w7A:p6".into(), "blocked".into());
        w.prime(&s);
        // Same status arriving after priming is not a transition.
        let ev = json!({"pane_id":"w7A:p6","agent_status":"blocked"});
        assert!(w.on_status(&ev, &s).is_none());
    }

    #[test]
    fn the_pane_you_are_looking_at_is_suppressed() {
        let mut w = watcher(false);
        w.last.insert("w7A:p6".into(), "working".into());
        let mut s = snap();
        s.focused_pane = Some("w7A:p6".into());
        let ev = json!({"pane_id":"w7A:p6","agent_status":"blocked"});
        assert!(w.on_status(&ev, &s).is_none());
        assert_eq!(w.suppressed, 1);
    }

    #[test]
    fn remote_only_ignores_local_panes() {
        let mut w = watcher(true);
        w.last.insert("w62:p1".into(), "working".into());
        let ev = json!({"pane_id":"w62:p1","agent_status":"blocked"});
        assert!(w.on_status(&ev, &snap()).is_none(), "local pane must be skipped");

        w.last.insert("w7A:p6".into(), "working".into());
        let ev = json!({"pane_id":"w7A:p6","agent_status":"blocked"});
        assert!(w.on_status(&ev, &snap()).is_some(), "remote pane must still notify");
    }
}
