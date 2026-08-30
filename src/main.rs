//! herdr-notify — desktop notifications for herdr agents, including the ones
//! running on other machines.

mod api;
mod exec;
mod notify;
mod watch;

const USAGE: &str = "\
herdr-notify — desktop notifications for herdr agents, local and mirrored

USAGE
    herdr-notify <COMMAND> [OPTIONS]

COMMANDS
    watch          follow agent state and notify on blocked / finished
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
