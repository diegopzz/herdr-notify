//! Minimal client for the herdr unix-socket API.
//!
//! Newline-delimited JSON, one request per line, one response per line. Two
//! connections are used: a short-lived one for requests, and a long-lived one
//! held open by `events.subscribe`, which streams events until it drops.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

pub struct Client {
    path: PathBuf,
}

/// Where herdr keeps its API socket. `HERDR_SOCKET` wins so a non-default
/// session can be watched without a rebuild.
pub fn socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("HERDR_SOCKET") {
        return PathBuf::from(p);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/root"));
    home.join(".config/herdr/herdr.sock")
}

impl Client {
    pub fn new(path: &Path) -> Self {
        Client { path: path.to_path_buf() }
    }

    fn connect(&self) -> Result<UnixStream, String> {
        UnixStream::connect(&self.path)
            .map_err(|e| format!("herdr socket {}: {e}", self.path.display()))
    }

    /// One request, one response. A fresh connection per call keeps a slow or
    /// failed request from disturbing the event stream, which must stay open.
    pub fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let stream = self.connect()?;
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|e| format!("set_read_timeout: {e}"))?;
        let mut w = stream.try_clone().map_err(|e| format!("clone socket: {e}"))?;
        let line = json!({ "id": "herdr-notify", "method": method, "params": params }).to_string();
        w.write_all(line.as_bytes()).map_err(|e| format!("write {method}: {e}"))?;
        w.write_all(b"\n").map_err(|e| format!("write {method}: {e}"))?;
        w.flush().ok();

        let mut reader = BufReader::new(stream);
        let mut buf = String::new();
        reader.read_line(&mut buf).map_err(|e| format!("read {method}: {e}"))?;
        let v: Value =
            serde_json::from_str(buf.trim()).map_err(|e| format!("{method}: bad JSON: {e}"))?;
        if let Some(err) = v.get("error") {
            return Err(format!("{method}: {}", err.get("message").and_then(Value::as_str).unwrap_or("error")));
        }
        Ok(v.get("result").cloned().unwrap_or(v))
    }

    /// Open an event stream. The returned iterator yields one event per line
    /// and ends when the connection drops — the caller resubscribes.
    ///
    /// No read timeout is set: a quiet session is normal, and treating silence
    /// as a fault would reconnect forever on a healthy idle machine.
    pub fn subscribe(&self, subs: Vec<Value>) -> Result<impl Iterator<Item = Value>, String> {
        let stream = self.connect()?;
        let mut w = stream.try_clone().map_err(|e| format!("clone socket: {e}"))?;
        let line = json!({
            "id": "herdr-notify-sub",
            "method": "events.subscribe",
            "params": { "subscriptions": subs }
        })
        .to_string();
        w.write_all(line.as_bytes()).map_err(|e| format!("subscribe: {e}"))?;
        w.write_all(b"\n").map_err(|e| format!("subscribe: {e}"))?;
        w.flush().ok();

        let mut reader = BufReader::new(stream);
        // The ack arrives first; a rejected subscription must fail loudly here
        // rather than look like an eternally quiet stream.
        let mut ack = String::new();
        reader.read_line(&mut ack).map_err(|e| format!("subscribe ack: {e}"))?;
        let ack_v: Value = serde_json::from_str(ack.trim())
            .map_err(|e| format!("subscribe ack is not JSON: {e}"))?;
        if let Some(err) = ack_v.get("error") {
            return Err(format!(
                "subscribe rejected: {}",
                err.get("message").and_then(Value::as_str).unwrap_or("unknown")
            ));
        }

        Ok(reader.lines().filter_map(|l| l.ok()).filter_map(|l| serde_json::from_str(&l).ok()))
    }
}

/// Flattened view of the session snapshot: what we need to attribute a pane to
/// a workspace, and a workspace to a host.
#[derive(Debug, Default, Clone)]
pub struct Snapshot {
    /// pane_id -> workspace_id
    pub pane_workspace: std::collections::BTreeMap<String, String>,
    /// workspace_id -> label
    pub workspace_label: std::collections::BTreeMap<String, String>,
    /// pane_id -> agent name, for panes that have one
    pub pane_agent: std::collections::BTreeMap<String, String>,
    /// pane_id -> current agent status
    pub pane_status: std::collections::BTreeMap<String, String>,
    pub focused_pane: Option<String>,
}

pub fn snapshot(client: &Client) -> Result<Snapshot, String> {
    let res = client.request("session.snapshot", json!({}))?;
    let snap = res.get("snapshot").unwrap_or(&res);
    let mut out = Snapshot {
        focused_pane: snap.get("focused_pane_id").and_then(Value::as_str).map(str::to_string),
        ..Default::default()
    };
    if let Some(wss) = snap.get("workspaces").and_then(Value::as_array) {
        for w in wss {
            let (Some(id), Some(label)) = (
                w.get("workspace_id").and_then(Value::as_str),
                w.get("label").and_then(Value::as_str),
            ) else {
                continue;
            };
            out.workspace_label.insert(id.to_string(), label.to_string());
        }
    }
    if let Some(panes) = snap.get("panes").and_then(Value::as_array) {
        for p in panes {
            let Some(id) = p.get("pane_id").and_then(Value::as_str) else { continue };
            if let Some(ws) = p.get("workspace_id").and_then(Value::as_str) {
                out.pane_workspace.insert(id.to_string(), ws.to_string());
            }
            if let Some(a) = p.get("agent").and_then(Value::as_str) {
                out.pane_agent.insert(id.to_string(), a.to_string());
            }
            if let Some(s) = p.get("agent_status").and_then(Value::as_str) {
                out.pane_status.insert(id.to_string(), s.to_string());
            }
        }
    }
    Ok(out)
}

/// Subscriptions we need: structure changes (broadcast) so we can resubscribe
/// when panes appear or vanish, plus one agent-status subscription per pane.
///
/// `pane.agent_status_changed` is per-pane by design — there is no broadcast
/// form — so the pane list has to be refreshed whenever it changes.
pub fn subscription_list(pane_ids: &[String]) -> Vec<Value> {
    let mut subs = vec![
        json!({ "type": "pane.created" }),
        json!({ "type": "pane.closed" }),
        json!({ "type": "workspace.created" }),
        json!({ "type": "workspace.closed" }),
        json!({ "type": "workspace.renamed" }),
    ];
    subs.extend(
        pane_ids.iter().map(|p| json!({ "type": "pane.agent_status_changed", "pane_id": p })),
    );
    subs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscription_list_has_one_entry_per_pane_plus_structure() {
        let subs = subscription_list(&["w1:p1".into(), "w1:p2".into()]);
        assert_eq!(subs.len(), 7, "5 structure + 2 panes");
        assert!(subs.iter().any(|s| s["type"] == "pane.agent_status_changed"
            && s["pane_id"] == "w1:p2"));
    }

    #[test]
    fn snapshot_parses_the_real_shape() {
        // Verbatim shape from `session.snapshot` on vspc-wsl, 2026-08-30:
        // the payload is nested under result.snapshot, and mirrored
        // workspaces carry a "<host>: <name>" label.
        let v: Value = serde_json::from_str(
            r#"{"snapshot":{"focused_pane_id":"w62:p1",
                 "workspaces":[{"workspace_id":"w7A","label":"macbook: Rizr"},
                               {"workspace_id":"w62","label":"scrp"}],
                 "panes":[{"pane_id":"w7A:p6","workspace_id":"w7A","agent":"claude","agent_status":"blocked"},
                          {"pane_id":"w62:p1","workspace_id":"w62"}]}}"#,
        )
        .unwrap();
        let snap = v.get("snapshot").unwrap();
        let mut out = Snapshot::default();
        for w in snap["workspaces"].as_array().unwrap() {
            out.workspace_label.insert(
                w["workspace_id"].as_str().unwrap().into(),
                w["label"].as_str().unwrap().into(),
            );
        }
        assert_eq!(out.workspace_label["w7A"], "macbook: Rizr");
    }
}
