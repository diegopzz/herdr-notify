//! herdr-notify — desktop notifications for herdr agents, including the ones
//! running on other machines.

mod api;
mod exec;
mod notify;
mod protocol;
mod state;
mod watch;

const USAGE: &str = "\
herdr-notify — desktop notifications for herdr agents, local and mirrored

USAGE
    herdr-notify <COMMAND> [OPTIONS]

COMMANDS
    watch          follow agent state and notify (runs in the foreground)
    start          start the watcher in the background
    stop           stop a background watcher
    status         is a watcher running, and what did it last report
    focus          jump to the pane a notification was about
    handle-uri     handle a clicked notification (herdr-notify: URI)
    register-protocol
                   register the URI scheme so a Windows toast click works
    doctor         report what this host can actually deliver, and why
    test           send one notification through the detected backend
    version        print the version

OPTIONS
    --remote-only  notify only for panes on other machines (via herdr-mirror)
    --pane <id>    focus: which pane (default: the last notified)
    --workspace <id>
                   focus: which workspace to switch to first
    --verbose      log every decision to stderr
    -h, --help     this text

EXIT CODES
    0 ok   1 nothing can be delivered on this host   3 usage error
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        eprint!("{USAGE}");
        std::process::exit(3);
    }
    let cmd = args[0].clone();
    let mut remote_only = false;
    let mut verbose = false;
    let mut pane: Option<String> = None;
    let mut workspace: Option<String> = None;
    let mut positional: Option<String> = None;
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--remote-only" => remote_only = true,
            "--verbose" => verbose = true,
            "--pane" => pane = it.next().cloned(),
            "--workspace" => workspace = it.next().cloned(),
            // handle-uri is invoked by the shell, which hands us the URI as a
            // bare argument; no other command takes a positional.
            other if !other.starts_with('-') && positional.is_none() => {
                positional = Some(other.to_string())
            }
            other => {
                eprintln!("herdr-notify: unknown option: {other}");
                eprintln!();
                eprint!("{USAGE}");
                std::process::exit(3);
            }
        }
    }
    let focus_target =
        pane.map(|pane_id| protocol::FocusTarget { pane_id, workspace_id: workspace });

    let backend = notify::detect();
    let socket = api::socket_path();
    let client = api::Client::new(&socket);

    let code = match cmd.as_str() {
        "version" => {
            println!("herdr-notify {}", env!("CARGO_PKG_VERSION"));
            0
        }
        "doctor" => doctor(&client, &socket, backend),
        "test" => match notify::show(backend, "herdr-notify", "delivery works", None) {
            Ok(true) => {
                println!("sent one notification via {backend}");
                0
            }
            Ok(false) => {
                eprintln!("no delivery backend on this host — run `herdr-notify doctor`");
                1
            }
            Err(e) => {
                eprintln!("delivery failed: {e}");
                1
            }
        },
        "focus" => cmd_focus(&client, focus_target),
        "handle-uri" => cmd_handle_uri(&client, positional.as_deref()),
        "register-protocol" => cmd_register_protocol(),
        "status" => cmd_status(),
        "stop" => cmd_stop(),
        "start" => cmd_start(remote_only, verbose),
        "watch" => {
            if backend == notify::Backend::None {
                eprintln!("herdr-notify: nothing on this host can show a notification.");
                eprintln!("Run `herdr-notify doctor` for what is missing.");
                return std::process::exit(1);
            }
            watch::run(client, backend, remote_only, verbose)
        }
        other => {
            eprintln!("herdr-notify: unknown command: {other}\n");
            eprint!("{USAGE}");
            3
        }
    };
    std::process::exit(code);
}

/// Say what this host can do and, when it cannot, name the reason.
///
/// This exists because the failure being worked around is a *silent* one. A
/// notifier that quietly delivers nothing is worse than no notifier, so the
/// tool has to be able to prove its own delivery path on demand.
fn doctor(client: &api::Client, socket: &std::path::Path, backend: notify::Backend) -> i32 {
    println!("herdr-notify doctor\n");
    println!("  socket    : {}", socket.display());
    let hosts = watch::load_mirror_hosts();
    println!(
        "  hosts     : {}",
        if hosts.is_empty() {
            "(none known — remote panes will not be attributed)".to_string()
        } else {
            hosts.iter().cloned().collect::<Vec<_>>().join(", ")
        }
    );
    match api::snapshot(client) {
        Ok(s) => {
            let remote = s
                .pane_workspace
                .values()
                .filter_map(|w| s.workspace_label.get(w))
                .filter(|l| watch::split_host(l, &hosts).0.is_some())
                .count();
            println!("  herdr     : reachable — {} panes ({remote} mirrored)", s.pane_workspace.len());
        }
        Err(e) => println!("  herdr     : UNREACHABLE — {e}"),
    }
    println!("  delivery  : {backend}");

    if backend == notify::Backend::None {
        println!("\n  Nothing here can show a notification. Checked:");
        println!(
            "    powershell.exe (WSL→Windows) : {}",
            yes_no(notify::powershell_bin().is_some())
        );
        println!("    notify-send                  : {}", yes_no(exec::have("notify-send")));
        println!(
            "    DISPLAY / WAYLAND_DISPLAY    : {}",
            yes_no(
                std::env::var_os("DISPLAY").is_some()
                    || std::env::var_os("WAYLAND_DISPLAY").is_some()
            )
        );
        println!(
            "\n  Note: on WSL, `notify-send` present is NOT enough — there is no\n  \
             notification daemon, so it fails with \"org.freedesktop.Notifications\n  \
             was not provided by any .service files\". The Windows path is the one\n  \
             that works."
        );
        return 1;
    }
    println!("\n  Send a real one with: herdr-notify test");
    0
}

fn yes_no(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}

/// Jump to the pane the last notification was about.
///
/// This is the answer to "can I click the notification?" — on WSL you cannot:
/// a Windows toast can only call back into a process with a registered
/// AppUserModelID and a COM activator, which a Linux binary has no way to be.
/// So the jump is a keypress instead. Bind it once and the toast becomes
/// actionable without ever touching the mouse.
/// Focus a pane by id, or whatever the last notification was about.
fn cmd_focus(client: &api::Client, target: Option<protocol::FocusTarget>) -> i32 {
    let (pane_id, workspace_id, label) = match target {
        Some(t) => (t.pane_id.clone(), t.workspace_id.clone(), t.pane_id),
        None => match state::load_last() {
            Some(last) => (last.pane_id, last.workspace_id, last.title),
            None => {
                eprintln!("herdr-notify: nothing has been notified yet");
                return 1;
            }
        },
    };
    // Focus the workspace first: focusing a pane in a workspace you are not in
    // leaves you looking at the wrong screen on some layouts.
    if let Some(ws) = &workspace_id {
        if let Err(e) = client.request("workspace.focus", serde_json::json!({ "workspace_id": ws })) {
            eprintln!("herdr-notify: workspace.focus: {e}");
        }
    }
    match client.request("pane.focus", serde_json::json!({ "pane_id": pane_id })) {
        Ok(_) => {
            println!("{pane_id} → {label}");
            0
        }
        Err(e) => {
            // The usual cause is a pane that has since closed, which is worth
            // saying plainly rather than as a raw socket error.
            eprintln!("herdr-notify: cannot focus {pane_id} ({e})");
            1
        }
    }
}

/// Handle a click. The shell hands us the whole URI as one argument.
fn cmd_handle_uri(client: &api::Client, uri: Option<&str>) -> i32 {
    let Some(uri) = uri else {
        eprintln!("herdr-notify: handle-uri needs a {} URI", protocol::SCHEME);
        return 3;
    };
    match protocol::parse_focus_uri(uri) {
        // An unparseable URI falls back to the last notification rather than
        // failing: the user clicked a toast, and going somewhere sensible
        // beats an error they will never see.
        None => {
            eprintln!("herdr-notify: not a focus URI, using the last notification: {uri}");
            cmd_focus(client, None)
        }
        Some(t) => cmd_focus(client, Some(t)),
    }
}

/// Register the URI scheme so a Windows toast click reaches back into WSL.
///
/// Two HKCU keys, no admin rights and no packaged identity — see the module
/// note in `protocol.rs` for why this works where a COM activator would be
/// needed for `activationType="foreground"`.
fn cmd_register_protocol() -> i32 {
    let Some(ps) = notify::powershell_bin() else {
        eprintln!("herdr-notify: register-protocol is for WSL; powershell.exe not found");
        return 1;
    };
    let exe = match std::env::current_exe() {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(e) => {
            eprintln!("herdr-notify: cannot find my own path: {e}");
            return 1;
        }
    };
    // -d only when we know the distro. Without it wsl.exe uses the default,
    // which is right far more often than a guessed name would be.
    let distro = std::env::var("WSL_DISTRO_NAME").ok().filter(|s| !s.is_empty());
    let d = match &distro {
        Some(n) => format!(" -d {n}"),
        None => String::new(),
    };
    let command = format!("wsl.exe{d} -e {exe} handle-uri \"%1\"");
    let key = format!("HKCU:\\Software\\Classes\\{}", protocol::SCHEME);
    let script = format!(
        "New-Item -Path '{key}' -Force | Out-Null; \
         Set-ItemProperty -Path '{key}' -Name '(Default)' -Value 'URL:{scheme}'; \
         Set-ItemProperty -Path '{key}' -Name 'URL Protocol' -Value ''; \
         New-Item -Path '{key}\\shell\\open\\command' -Force | Out-Null; \
         Set-ItemProperty -Path '{key}\\shell\\open\\command' -Name '(Default)' -Value '{cmd}'; \
         Write-Output 'registered'",
        key = key,
        scheme = protocol::SCHEME,
        cmd = command.replace('\'', "''")
    );
    match exec::run(&ps, &["-NoProfile", "-Command", &script], std::time::Duration::from_secs(30)) {
        Ok(out) if out.ok() => {
            println!("registered {}: → {command}", protocol::SCHEME);
            println!("click a notification to jump to the pane it is about");
            0
        }
        Ok(out) => {
            eprintln!("herdr-notify: registration failed: {}", out.trimmed());
            1
        }
        Err(e) => {
            eprintln!("herdr-notify: {ps}: {e}");
            1
        }
    }
}

fn cmd_status() -> i32 {
    match state::running_pid() {
        Some(pid) => println!("watcher running (pid {pid})"),
        None => println!("watcher not running"),
    }
    match state::load_last() {
        Some(l) => println!("last notified: {} — {}", l.pane_id, l.title),
        None => println!("last notified: (nothing yet)"),
    }
    0
}

fn cmd_stop() -> i32 {
    let Some(pid) = state::running_pid() else {
        println!("no watcher running");
        return 0;
    };
    // SIGTERM by pid, never `pkill -f herdr-notify` — that pattern matches the
    // shell running it and kills its own caller.
    let ok = std::process::Command::new("kill")
        .arg(pid.to_string())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        state::clear_pid();
        println!("stopped watcher (pid {pid})");
        0
    } else {
        eprintln!("herdr-notify: could not stop pid {pid}");
        1
    }
}

/// Spawn a detached watcher. Used by the plugin's startup hook, which herdr
/// documents as one-shot: the hook spawns this and exits, rather than being
/// held open as a supervised daemon.
fn cmd_start(remote_only: bool, verbose: bool) -> i32 {
    if let Some(pid) = state::running_pid() {
        println!("watcher already running (pid {pid})");
        return 0;
    }
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("herdr-notify: cannot find own path: {e}");
            return 1;
        }
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("watch");
    if remote_only {
        cmd.arg("--remote-only");
    }
    if verbose {
        cmd.arg("--verbose");
    }
    let log = state::state_dir().join("watch.log");
    let _ = std::fs::create_dir_all(state::state_dir());
    if let Ok(f) = std::fs::File::create(&log) {
        let err = match f.try_clone() {
            Ok(c) => c,
            Err(_) => return 1,
        };
        cmd.stdout(f).stderr(err);
    }
    cmd.stdin(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(child) => {
            println!("watcher started (pid {}), logging to {}", child.id(), log.display());
            0
        }
        Err(e) => {
            eprintln!("herdr-notify: spawn failed: {e}");
            1
        }
    }
}
