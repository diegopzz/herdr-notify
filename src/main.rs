//! herdr-notify — desktop notifications for herdr agents, including the ones
//! running on other machines.

mod api;
mod exec;
mod notify;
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
    focus          jump to the pane the last notification was about
    doctor         report what this host can actually deliver, and why
    test           send one notification through the detected backend
    version        print the version

OPTIONS
    --remote-only  notify only for panes on other machines (via herdr-mirror)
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
    let remote_only = args.iter().any(|a| a == "--remote-only");
    let verbose = args.iter().any(|a| a == "--verbose");
    for a in args.iter().skip(1) {
        if !matches!(a.as_str(), "--remote-only" | "--verbose") {
            eprintln!("herdr-notify: unknown option: {a}\n");
            eprint!("{USAGE}");
            std::process::exit(3);
        }
    }

    let backend = notify::detect();
    let socket = api::socket_path();
    let client = api::Client::new(&socket);

    let code = match cmd.as_str() {
        "version" => {
            println!("herdr-notify {}", env!("CARGO_PKG_VERSION"));
            0
        }
        "doctor" => doctor(&client, &socket, backend),
        "test" => match notify::show(backend, "herdr-notify", "delivery works") {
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
        "focus" => cmd_focus(&client),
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
fn cmd_focus(client: &api::Client) -> i32 {
    let Some(last) = state::load_last() else {
        eprintln!("herdr-notify: nothing has been notified yet");
        return 1;
    };
    // Focus the workspace first: focusing a pane in a workspace you are not in
    // leaves you looking at the wrong screen on some layouts.
    if let Some(ws) = &last.workspace_id {
        if let Err(e) = client.request("workspace.focus", serde_json::json!({ "workspace_id": ws })) {
            eprintln!("herdr-notify: workspace.focus: {e}");
        }
    }
    match client.request("pane.focus", serde_json::json!({ "pane_id": last.pane_id })) {
        Ok(_) => {
            println!("{} → {}", last.pane_id, last.title);
            0
        }
        Err(e) => {
            // The usual cause is a pane that has since closed, which is worth
            // saying plainly rather than as a raw socket error.
            eprintln!("herdr-notify: cannot focus {} ({e})", last.pane_id);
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
