# herdr-notify

Desktop notifications for [herdr](https://herdr.dev) agents — including the
ones running on **other machines**.

If an agent on your laptop blocks waiting for input while you are sitting at
your desktop, you should be told. This tells you, and it names the machine:

```
claude needs your input — macbook
macos screenshot upload automation  (w6J:p7)
```

## Why herdr's own notifications may not reach you

herdr has a notification system (`[ui.toast]`), and where it works you do not
need this. It runs inside the herdr **server** process, so it can only reach a
desktop the *server* can see. On a headless server — WSL, a systemd user
service, a box you SSH into — it cannot, **and it fails silently**: the
delivery call returns "not shown" rather than an error, so a configured
notification that never appears looks exactly like a machine with nothing
wrong.

Measured on WSL, 2026-08-30:

| Setting | What actually happens |
|---|---|
| `delivery = "system"` | Returns early unless `DISPLAY` or `WAYLAND_DISPLAY` is set. Under systemd neither is. |
| …with `DISPLAY` set | Still nothing: WSL has no notification daemon — `notify-send` fails with `org.freedesktop.Notifications was not provided by any .service files`. |
| `delivery = "terminal"` | Reads `TERM_PROGRAM` from the *server* process, which under systemd has no `TERM` at all — and the server's stdout goes to the journal, not to your terminal. |
| `delivery = "herdr"` | Works — but it is an in-app toast, so you only see it while looking at herdr. |

`herdr-notify` delivers **out of process** instead, from a child that can reach
whatever the host really has: on WSL it hands the toast to Windows through
`powershell.exe`.

## What it notifies on

The same two transitions herdr itself considers worth interrupting you for, and
no more — a notifier that fires on every state change gets muted within a day,
and then it is worth nothing.

- **needs your input** — an agent became `blocked`
- **finished** — an agent went `working` → `idle`/`done`

Suppressed: the pane you are currently focused on, the backlog that already
existed when the watcher started, and `unknown` in either direction (herdr
reports it while detection settles; treating it as a state produces a burst of
false pairs on every redraw).

## Install

As a herdr plugin:

```bash
herdr plugin install diegopzz/herdr-notify
```

No Rust toolchain needed — the build step downloads the prebuilt binary for
your platform and verifies its SHA256 before running it. A source build is the
fallback when there is no prebuilt for your target. (One machine in the fleet
this was written for has no cargo at all, so requiring a toolchain would make
it uninstallable exactly where it is most useful.)

The plugin starts the watcher on herdr startup and again after a live handoff,
and gives you these actions:

| Action | |
|---|---|
| `Notify: start` / `stop` / `status` | control the background watcher |
| `Notify: go to the last notified pane` | jump to whatever the toast was about |
| `Notify: send a test notification` | prove delivery works |
| `Notify: doctor` | what this host can deliver, and why not |

Bind the jump to a key in `~/.config/herdr/config.toml`:

```toml
[[keys.command]]
key = "prefix+n"
type = "plugin_action"
command = "herdr-notify.focus"
description = "go to the last notified pane"
```

### Standalone

```bash
git clone https://github.com/diegopzz/herdr-notify
cd herdr-notify
cargo build --release
install -m 0755 target/release/herdr-notify ~/.local/bin/

herdr-notify doctor     # what can this host deliver, and why not
herdr-notify test       # send one, right now
herdr-notify start      # background watcher
```

### Run it always (systemd user service)

```ini
# ~/.config/systemd/user/herdr-notify.service
[Unit]
Description=herdr-notify
# Not Requires=: herdr going away is a reconnect, not a reason to die.
After=herdr.service

[Service]
ExecStart=%h/.local/bin/herdr-notify watch --verbose
Restart=on-failure
RestartSec=5
# Exit 1 means "nothing on this host can deliver" — retrying cannot fix that.
RestartPreventExitStatus=1

[Install]
WantedBy=default.target
```

```bash
systemctl --user daemon-reload && systemctl --user enable --now herdr-notify
```

## Commands

| | |
|---|---|
| `watch` | follow agent state and notify, in the foreground. `--remote-only` for other machines only, `--verbose` to log every decision |
| `start` / `stop` / `status` | run the watcher in the background |
| `focus` | jump to the pane the last notification was about |
| `doctor` | report what this host can deliver, and name what is missing when it cannot |
| `test` | send one notification through the detected backend |

Exit codes: `0` ok · `1` nothing can be delivered on this host · `3` usage error.

## Delivery backends

Detected automatically, WSL first — it looks like Linux to every other probe,
and every native Linux path on it is a dead end.

| Host | Backend |
|---|---|
| WSL | Windows toast via `powershell.exe` (WinRT) |
| macOS | `osascript display notification` |
| Linux with a desktop | `notify-send` |
| anything else | none — `doctor` says so instead of pretending |

`powershell.exe` is resolved from PATH **and** from its fixed Windows location,
because systemd hands a service a minimal PATH with none of the `/mnt/c`
interop entries a login shell has. Without that fallback the service would be
silently backend-less on the exact machine it was built for, while working
perfectly when tested by hand.

## Remote agents

Remote panes arrive through
[herdr-mirror](https://github.com/nikok6/herdr-mirror), which reports remote
agent state into your local herdr as first-class pane state. So no SSH
connection of our own is needed — by the time we see it, a MacBook agent
blocking is just a local state change.

The host name comes from the mirror's workspace label prefix
(`macbook: Rizr`), matched against the host list in
`~/.config/herdr-mirror/hosts.toml` (or `~/.config/herdr-notify/hosts.toml`).
It is matched against known hosts rather than by shape on purpose: an ordinary
local workspace named `fix: the thing` would otherwise be reported as living
on a machine called `fix`.

## Clicking the notification

You cannot — not on WSL. A Windows toast can only call back into a process
that registered an AppUserModelID and a COM activator, and a Linux binary has
no way to be one.

So the jump is a keypress instead: `herdr-notify focus` sends you to the pane
the last notification was about, focusing its workspace first. Bind it once
(see above) and the toast becomes actionable without touching the mouse. The
target is recorded *before* delivery is attempted, so it works even when the
toast itself fails — which is exactly when you most want to find the pane.

## Known limitation

An explicit `notification.show` raised **on** a remote host cannot be
forwarded by anything today. herdr's subscribable events are only
`pane.output_matched`, `pane.agent_status_changed` and `pane.scroll_changed` —
`notification.show` is a request, not an event, so there is nothing to observe.
Agent *state* is covered; arbitrary remote toasts are not, until herdr grows an
event for them.

## License

MIT
