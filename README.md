*[Version française](README.fr.md)*

# wlmouse-tray

A small daemon that shows the battery level of a **WLMOUSE Beast Max** mouse
in the system tray (KDE Plasma 6 / Wayland, via StatusNotifierItem).

- The icon shows the percentage directly, colored according to the level.
- A gold frame surrounds it while charging, and a "zz" is shown when the
  mouse is asleep.
- Desktop notifications warn when the battery drops to 20 %, then to
  10 %; they re-arm once the level is back above 25 %.
- Left-clicking the icon re-reads the battery right away; right-clicking
  opens the menu, which lets you change the DPI stage, the profile and the
  polling rate, and launch the official configurator if it is installed.
- The daemon follows the mouse whether it is connected by cable or through
  the wireless receiver, and switches between the two on its own.
- A systemd user service starts it with the graphical session.

The interface (menu labels, tooltip, notifications) is currently in French;
the labels quoted below are given as they appear, with an English gloss.

## Credits

Communication with the mouse relies on the `wlmouse-core` crate from the
[joaquimoiio/softwares](https://github.com/joaquimoiio/softwares) repository
(MIT license), used as a git dependency pinned to a specific commit.

## Building

```sh
cargo build --release
```

The binary is then in `target/release/wlmouse-tray`.

## Installation

Everything happens in the user's account, without `sudo` (except, if
needed, for the udev rule below).

1. Build and install the binary into `~/.cargo/bin/`:

   ```sh
   cargo install --path . --locked
   ```

2. Install the systemd user service, which starts the daemon with the
   graphical session (Plasma 6 reaches `graphical-session.target`) and
   restarts it if it crashes. First quit any instance started by hand
   (right-click → **Quitter** (Quit)), otherwise two icons will show up:

   ```sh
   mkdir -p ~/.config/systemd/user
   cp contrib/wlmouse-tray.service ~/.config/systemd/user/
   systemctl --user daemon-reload
   systemctl --user enable --now wlmouse-tray.service
   ```

   The service assumes the binary is at `~/.cargo/bin/wlmouse-tray`; if
   `CARGO_INSTALL_ROOT` or `CARGO_HOME` points elsewhere, adjust the
   `ExecStart=` line in the copy.

3. Follow the daemon's messages:

   ```sh
   journalctl --user -u wlmouse-tray -f
   ```

   (`systemctl --user status wlmouse-tray` for the service status.)
   Right-click → **Quitter** stops the daemon without it being restarted; it
   comes back at the next session, or with `systemctl --user start wlmouse-tray`.

To update: run `cargo install --path . --locked` again, then
`systemctl --user restart wlmouse-tray`.

### Mouse access

The daemon opens the mouse's `/dev/hidraw*` nodes for reading and writing.
Check with `ls -l /dev/hidraw*`: if they are, for example,
`crw-rw---- root users` and the user is in the `users` group (`id`), there
is nothing to do. Otherwise, the udev rule provided by
[joaquimoiio/softwares](https://github.com/joaquimoiio/softwares) grants
access to the session user (this is the only step that requires `sudo`):

```
# /etc/udev/rules.d/70-perifericos-hid.rules
KERNEL=="hidraw*", ATTRS{idVendor}=="36a7", TAG+="uaccess"
```

then `sudo udevadm control --reload && sudo udevadm trigger` (or unplug
and replug the receiver).

### Uninstalling

```sh
systemctl --user disable --now wlmouse-tray.service
rm ~/.config/systemd/user/wlmouse-tray.service
systemctl --user daemon-reload
cargo uninstall wlmouse-tray
```

## Usage

```sh
cargo run --release
```

With no option, the daemon follows the real mouse (cable preferred over the
receiver; a switch is detected within 2 seconds). It passively listens to
the mouse's notifications (battery, sleep, profile, DPI), without getting in
the way of other programs, and only queries it at startup, on wake-up, and
after 5 minutes without battery news (every 30 seconds if the mouse has no
notification interface), never more than once every 5 seconds.

Left-clicking the icon requests a reading right away; right-clicking opens
the menu (see "Menu" below). No notification or message: the icon updates
with the result. The reading follows almost the same rules as the others:
if the previous command was less than a second ago, if `wlmouse-app` is
running or if the lock below is held, it waits until the way is clear
(checked every second) and then goes out on its own. Several clicks in
quick succession give only one reading; a sleeping mouse shows as
"en veille" (asleep), with no retry. If the mouse is not detected, the
click simply restarts the search.

Before each command, it takes an exclusive lock (`flock`), without
waiting, on `$XDG_RUNTIME_DIR/wlmouse.lock` (failing that
`/run/user/<uid>/wlmouse.lock`, otherwise `/tmp/wlmouse-<uid>.lock`) and
releases it as soon as the command is done; if another program holds it,
the reading is postponed by a second. The file is created with mode
`0600`; a symbolic link or a file owned by another user is rejected, and
the command is then sent without the lock. Since the official configurator
does not take this lock, no command is sent either while a `wlmouse-app`
process is running.

The old `--hidraw` option is still accepted and changes nothing.

To see the raw notifications and readings on standard error:

```sh
WLMOUSE_TRAY_DEBUG=1 cargo run --release
```

### Menu

Right-clicking opens the menu: the battery status, then three submenus,
then **Ouvrir le configurateur** (Open the configurator, if available) and
**Quitter** (Quit).

- **DPI**: the DPI stages of the active profile, as set in the mouse
  ("800", or "800×600" if X and Y differ); the active stage is checked.
  Picking a stage activates it; the table itself is never modified. A press
  on the mouse's DPI button is picked up immediately.
- **Profil** (Profile): the mouse's three profiles. The factory names are
  not readable, so they often show as "Profil 1", "Profil 2", "Profil 3".
  After a profile change, its DPI and polling rate are re-read.
- **Polling**: 125, 250, 500 and 1000 Hz over the cable; through the
  wireless receiver, 2000, 4000 and 8000 Hz as well. Since the 4K and 8K
  receivers share the same USB ID, they cannot be told apart: all rates are
  offered, and the mouse rejects those its receiver does not support (the
  rejection is logged, the setting does not change).

The check mark only moves once the mouse has confirmed the setting: a
rejected or lost choice leaves the menu as it was. As with the left click,
a change waits at most one second after the previous command, and two
choices in quick succession in the same submenu only send the last one.

The submenus are greyed out while the settings are not known, when the
mouse is asleep or absent, when the lock is held by another program, and
while `wlmouse-app` is running. In that last case, a requested change is
dropped (and logged) rather than kept for later; the menu comes back about
a second after the application closes, and all settings are then re-read,
since the application may have changed them.

**Ouvrir le configurateur** only appears if a `wlmouse-app` executable is
in the daemon's `PATH`. When started by hand, that is the terminal's;
under the systemd service, it is the user's systemd manager's, which may
not include `~/.local/bin`. To add it, run
`systemctl --user edit wlmouse-tray`, then in the `[Service]` section:
`Environment=PATH=%h/.local/bin:/usr/local/bin:/usr/bin` (adjust as
needed). The daemon launches the configurator without a shell; the
submenus are greyed out while it runs. Under the service, it launches it
via `systemd-run --user --scope` in a separate unit: quitting or
restarting the daemon does not close it. If `systemd-run` cannot be found,
it launches it directly, and the configurator then stops along with the
service (the log says so).

Known limitation: it is not yet known whether the mouse keeps the chosen
DPI stage, profile and polling rate after being unplugged or switched to
another receiver. The daemon re-reads everything on each new connection,
so the menu always shows what the mouse reports.

### Low battery alerts

A desktop notification warns when the battery drops to 20 %
("Pense à la brancher.", i.e. "Remember to plug it in."), then a second,
critical one at 10 %. Each is shown only once; they re-arm only when the
level goes back above 25 %, to avoid getting one on every small fluctuation
around the threshold or every loose contact of the charging cable. No
alert while charging; a level read as 0 % is ignored (it is not a real
measurement); a sleeping mouse counts with its last known level. If the
daemon starts already below a threshold, the corresponding alert is shown
once. The thresholds are fixed for now.

The mouse's `/dev/hidraw*` nodes must be readable and writable by the user
(see "Mouse access" above).

## Demo

To see the icon, tooltip and menu without a mouse, demo mode cycles
through fake states every 2 seconds (78 %, 42 % charging, 15 %, 5 %,
100 % charging, 42 % asleep, mouse not detected, unknown level):

```sh
cargo run --release -- --demo
```

Below 20 % and not charging, the item switches to "NeedsAttention" status.
Right-click → **Quitter** to stop.

The `--simulado` mode connects the real battery-reading code to the
simulated mouse from `wlmouse-core`, whose state changes every 2 seconds
(82 %, 60 % charging, 15 %, asleep, unplugged, 100 % charging) and which
reports it just like the real mouse:

```sh
cargo run --release -- --simulado
```

## License

MIT
