# The Hidra service: technical reference

For developers and for scripting. To use Hidra you do not need anything on this page: the app is meant to do all of it for you.

`hidrad` is the background service that talks to the mouse. The app talks to `hidrad` over D-Bus. `hidractl` is a command-line tool for diagnostics.

## What the packages install

| file | what it is |
|---|---|
| `/usr/bin/hidra`, `hidrad`, `hidra-tray`, `hidractl` | the app, the service, the top bar icon, the diagnostics tool |
| `/usr/lib/systemd/user/hidrad.service`, `hidra-tray.service` | user units, from `packaging/systemd/` |
| `/usr/share/dbus-1/services/io.github.giorgiomedico.Hidra.Daemon.service` | starts `hidrad.service` when a program calls the service |
| `/usr/lib/udev/rules.d/70-hidra.rules` | access to the receiver, to an MX Master 3S connected by Bluetooth and to `/dev/uinput` for the user at the computer |
| `/usr/share/gnome-shell/extensions/hidra@hidra-project/` | the GNOME Shell extension that tells `hidrad` which application is in front (see "The GNOME Shell extension"); the package does not enable it |
| `/usr/share/hidra/devices/` | device descriptions and pictures |
| `THIRD-PARTY-NOTICES`, in `/usr/share/doc/hidra/` or `/usr/share/licenses/hidra/` | licences of the libraries compiled into the programs, made by `packaging/third-party.py` |

The package enables nothing. Opening the app starts both units if they are not running. "Start Hidra at login" in the main menu enables or disables both (as `systemctl --user enable hidrad hidra-tray` does), and writes or deletes `~/.config/autostart/io.github.giorgiomedico.Hidra.Login.desktop`; what it shows is the state of `hidrad.service`. `hidra`, `hidrad`, `hidra-tray` and `hidractl` print their version with `--version`.

Both units belong to `graphical-session.target`: they start after the desktop, with its language and its rights on the devices, and stop with it. GNOME and KDE Plasma (started by systemd, its default) reach that target. On a desktop that does not, the autostart file starts the units, if `hidrad.service` is still enabled. A plain window manager that does not read autostart files either (i3, for example) starts nothing at login: the units start when the app is opened, or from that session's own startup file with `systemctl --user start hidrad hidra-tray`.

Files of an installation from source win over the packaged ones. Before you install a package, delete them:

```
systemctl --user disable --now hidrad hidra-tray
rm -f ~/.config/systemd/user/hidrad.service ~/.config/systemd/user/hidra-tray.service ~/.config/autostart/io.github.giorgiomedico.Hidra.Tray.desktop
sudo rm -f /etc/udev/rules.d/70-hidra.rules
cargo uninstall hidra-daemon hidra-tray
```

### Building the packages

`packaging/build.sh` makes the three packages in `dist/` (it needs [nfpm](https://nfpm.goreleaser.com)); `packaging/test-install.sh` installs, checks and removes one in a clean container. After a change to `packaging/scripts/`, run `packaging/test-scripts.sh --write` and then `packaging/test-scripts.sh`. A `v*` tag runs all of this on GitHub (`.github/workflows/release.yml`) and leaves a draft release.

## Permissions

`hidractl` needs read/write access to the receiver's `/dev/hidrawN`. Grant it with the udev rule in `data/udev/70-hidra.rules`, which tags the hidraw nodes of the Logi Bolt receiver (`046d:c548`) and of the MX Master 3S connected by Bluetooth (`0005:046D:B034`) with `uaccess`. It gives access to all programs of the user at the computer: they can read what the devices paired with that receiver send, a keyboard too, and change their settings. The last line does the same for `/dev/uinput`: those programs can send keys and clicks. Solaar and similar tools need the same rights. From source, install it as `/etc/udev/rules.d/70-hidra.rules`, then reload with `sudo udevadm control --reload && sudo udevadm trigger`, and replug the receiver (by Bluetooth, switch the mouse off and on).

The rule covers no other receiver or mouse, because Hidra supports no other. `hidrad` and `hidractl` do try every Logitech device that speaks HID++, so to develop support for one, give yourself access with a rule of your own, for example `/etc/udev/rules.d/71-hidra-dev.rules`, and reload as above:

```
# By USB, a cable or a receiver: the product id is in the output of lsusb.
KERNEL=="hidraw*", ATTRS{idVendor}=="046d", ATTRS{idProduct}=="c52b", TAG+="uaccess"
# By Bluetooth: 0005 is the bus, B023 the product.
KERNEL=="hidraw*", KERNELS=="0005:046D:B023.*", TAG+="uaccess"
```

## Running the service from source

1. Install the udev rule:

   ```
   sudo cp data/udev/70-hidra.rules /etc/udev/rules.d/ && sudo udevadm control --reload && sudo udevadm trigger
   ```

2. Install the daemon:

   ```
   cargo install --path crates/hidra-daemon
   ```

3. Install and start the user unit:

   ```
   mkdir -p ~/.config/systemd/user
   cp data/systemd/hidrad.service ~/.config/systemd/user/
   systemctl --user enable --now hidrad
   ```

4. Check that the daemon answers on D-Bus:

   ```
   busctl --user call io.github.giorgiomedico.Hidra.Daemon /io/github/giorgiomedico/Hidra io.github.giorgiomedico.Hidra1 ListDevices
   ```

`SetSettings(id, json)` takes a partial `Settings` JSON and merges it over the saved settings: fields you send replace the saved ones; fields you leave out are kept; `buttons` merge per control; send `{"type":"default"}` to unbind a control. It saves the result and returns; the daemon applies it to the device afterwards, and anything that could not be applied shows in the device's `errors` with a `DeviceChanged` signal (a device that does not answer is tried four times first). For example, `busctl --user call io.github.giorgiomedico.Hidra.Daemon /io/github/giorgiomedico/Hidra io.github.giorgiomedico.Hidra1 SetSettings ss <id> '{"dpi":1600}'` changes only the DPI.

`ListDevices` and `GetDevice` return one JSON `DeviceView` per device: `id`, `name`, `online`, `battery`, `settings`, `errors`, and two fields for apps:

- `caps`: what the device can do, read when `hidrad` last brought it up, or `null` if it has not been seen since `hidrad` started (then do not send settings the daemon would reject). It has `dpi` (`{"min","max","step"}` or `{"list":[...]}`, `null` if unreadable), `controls` (a list of `{"cid","divertable","raw_xy","virtual"}`), `thumb_wheel`, `hosts` (`null` if unknown) and `wheel_by_system` (`true` when the system drives the wheel's resolution, as by Bluetooth: it stays on whatever `wheel.high_res` says; otherwise left out).
- `gesture_threshold`: the effective gesture distance in raw movement units (50 when not set in the config).
- `apps`: the profiles per application, `{"<app id>": {"name", "settings"}}`, only what differs from `settings` (the default profile); left out when the device has none. See "Profiles per application".

`SetGestureThreshold(id, value)` (`s`, `q`) saves `gesture_threshold` for the device (10 to 500; anything else is rejected with `Invalid`), applies it and emits `DeviceChanged`. For example, `busctl --user call io.github.giorgiomedico.Hidra.Daemon /io/github/giorgiomedico/Hidra io.github.giorgiomedico.Hidra1 SetGestureThreshold sq <id> 80`.

`ExportSettings()` (returns `s`) returns the whole config as TOML, the text of a settings file.

`ImportSettings(text, replace)` (`s`, `b`) applies a settings file to the devices it names; devices it does not mention stay as they are. With `replace` a device's settings and gesture distance become the file's; without it the file's settings are laid over the saved ones and the file wins where both have a value (a control spelled two ways, `0x00C3` and `0x00c3`, counts as one). A button that is `default` in the file ends up not saved, and the local device name is kept. A file device whose id is unknown here but whose name is that of exactly one device here that the file does not mention, and which is the only unknown-here file device with that name, is applied to that device; otherwise it is added under its own id and applied when that mouse connects. Fields a connected device cannot take, such as a smartshift threshold outside 1 to 254, are dropped and listed in its `errors`, which show until the settings are applied again; for a device not seen since `hidrad` started they are saved and dropped when it connects. A `gesture_threshold` outside 10 to 500 in the file counts as not set. For a device whose DPI range could not be read, a file that changes its DPI (or a button that sets it) is refused with `Invalid`. The text is refused with `Invalid` (`not a settings file: ...` or `settings file from a newer version`) when it is over 1 MiB, is not a Hidra file, or has no devices; `Io` when the config is read-only or cannot be backed up or written. Nothing is changed on an error. Before writing, the daemon copies the config file beside itself to `config.toml.before-import-<time>` (`-1`, `-2`, ... if the name is taken; no copy when there is no config file yet). Each device that changed is applied if online and gets a `DeviceChanged`. Keys at the top level of the file that this version does not know are not imported. After a saved import the daemon keeps, in memory only, the config as it was and the ids the import added. A file can hold `command` actions, which run shell commands, and `sequence` actions with `keys` steps, which type by themselves: show both to the user before calling this.

`UndoImport()` (no arguments, no result) puts the config back as it was before the last saved import: devices the import added are removed, except one that has been seen since `hidrad` started (it stays, with no settings) and one that appeared since the import (it stays as it is). It works once; with nothing to undo it is refused with `Invalid("nothing to undo")`, and a failed save keeps it possible (`Io`). Like an import it is refused with `Io` when the config is read-only, applies online devices and gives a `DeviceChanged` for every device that changed, was removed or came back; it makes no backup copy.

`ListProblems` returns a list of codes (`as`) for what keeps the devices from working, empty when all is well. The app shows them in plain words; there is no signal, so ask again when it matters. The two access codes mean that the udev rule is missing or not active yet.

| code | meaning |
|---|---|
| `receiver-no-access` | a Logi Bolt receiver, or an MX Master 3S connected by Bluetooth, is there, but hidrad has no permission to open it (by Bluetooth, from the second attempt in a row) |
| `input-no-access` | hidrad cannot create its virtual input device (`/dev/uinput`), so no button action works; it tries again every second, and the buttons work as soon as it has access |
| `config-set-aside` | the config file was not valid, so hidrad moved it to `config.toml.bad-<time>` beside it and started with new settings; gone after the next change or start |
| `conflict:logid`, `conflict:solaar` | that program is running and drives the same mouse |

> **Warning:** do not run logid or Solaar at the same time as hidrad. They fight over the same device settings, and the mouse ends up with whichever one wrote last.

> **Note:** hidrad rewrites `~/.config/hidra/config.toml` whenever it saves, and comments are not kept. Stop hidrad before editing the file by hand, or the next save overwrites your edit.

## Running the app from source

With `hidrad` running, from the root of the repository (packages to install first: see [CONTRIBUTING.md](../CONTRIBUTING.md)):

```
HIDRA_DEVICES_DIR=$PWD/devices cargo run --release -p hidra-gui
```

## Top bar icon

`hidra-tray` is a small program (no GTK, about 6 MB of memory, no polling) that puts the Hidra logo in the top bar with the battery percentage of the lowest connected device beside it, and a menu with one line per device. It only reads from `hidrad`; it never changes a setting. It needs a StatusNotifierItem host: on Ubuntu this is the AppIndicator extension that is on by default; on other GNOME installs add the AppIndicator extension; KDE Plasma and most other desktops have it built in.

The packages install it and its unit. From source:

```
cargo install --path crates/hidra-tray
sed 's|/usr/bin|%h/.cargo/bin|' packaging/systemd/hidra-tray.service > ~/.config/systemd/user/hidra-tray.service
mkdir -p ~/.local/share/icons/hicolor/symbolic/apps
cp data/icons/io.github.giorgiomedico.Hidra-symbolic.svg ~/.local/share/icons/hicolor/symbolic/apps/
systemctl --user daemon-reload
systemctl --user enable --now hidra-tray
```

The copied file is the logo; to run from the source tree without it, set `HIDRA_ICONS_DIR` to the absolute path of `data/icons`. If the host is not there yet, or `hidrad` is not running, it waits and shows up by itself. "Open Hidra" starts the app, or brings its window to the front if it is already open; it looks for `hidra` next to `hidra-tray` first, then in `PATH`.

## Languages

The app, the top bar icon and the low-battery notification follow the session's language, or the one chosen in the app's main menu (saved in `~/.config/hidra/language`); without a translation they are in English. To add a language, copy `crates/hidra-config/lang/it.toml` to `lang/<code>.toml`, translate the right-hand side, and add its line to `CATALOGUES` in `crates/hidra-config/src/lang.rs`; the tests name every text that is missing.

## Importing from logiops

The app converts a `logid.cfg` (the menu row, there when `/etc/logid.cfg` exists, or a `*.cfg` picked with "Import settings…") into a settings file for the devices here, matched by name, and sends it through `ImportSettings`; the service knows nothing of logiops. With profiles, the one named by `default_profile` is taken. What has no place below is listed before anything is saved, by device when the file sets more than one.

| `logid.cfg` | in Hidra |
|---|---|
| `dpi` | the DPI, the nearest the mouse has; of a list only the first, and the list is said |
| `smartshift` | on, with its threshold; nothing if neither is written. `on: false` (free spin in logiops) is left out |
| `hiresscroll` | `true` or `false`: the wheel's high resolution; a group: that and its direction |
| `thumbwheel` | its direction; with `divert: true`, the sides that act `OnInterval` or `OnFewPixels` |
| `Keypress`, `ChangeHost` with a number | the same actions |
| `CycleDPI` for the first sensor | the same, its values sorted and each once |
| `ToggleSmartShift` | on the mode button (`0x00C4`), what it does by itself. Left out anywhere else: it switches ratchet and free spin, which no action here does |
| `Gestures` with `OnRelease` or `OnThreshold` | the gesture button's directions (`OnThreshold` does nothing on `None`) |
| gesture `threshold` | the gesture distance, when the moves brought over have the same one (one with none written counts as 50); none written at all: not changed |

What a `hiresscroll` or `thumbwheel` group does not write, or what of it is left out, stays as the mouse has it when merging; replacing takes the file alone. A group that sets nothing Hidra can use changes nothing.

## Buttons and gestures

hidrad can bind actions to the mouse buttons, the gesture button and the thumb wheel. This replaces logid; stop logid and quit Solaar first, or both programs act on the same press (hidrad warns at start if it sees them running).

### Configuration

Bindings live in `~/.config/hidra/config.toml`, per device, under `default.buttons` (key: the control id as `"0x00C3"`) and `default.thumbwheel`. Key names are evdev names (`KEY_LEFTCTRL`, `KEY_PLAYPAUSE`, `BTN_MIDDLE`), the same ones `logid.cfg` uses. An example (full file: `tests/fixtures/example-config.toml`):

```toml
[devices.12345678.default.thumbwheel]
inverted = false
interval = 2
left = { type = "keys", keys = ["KEY_VOLUMEDOWN"] }
right = { type = "keys", keys = ["KEY_VOLUMEUP"] }

[devices.12345678.default.buttons."0x00C4"]
type = "keys"
keys = ["KEY_PLAYPAUSE"]

[devices.12345678.default.buttons."0x00C3"]
type = "gestures"
none = { type = "keys", keys = ["KEY_LEFTMETA"] }
up = { type = "keys", keys = ["KEY_LEFTCTRL", "KEY_LEFTSHIFT", "KEY_T"] }
down = { type = "keys", keys = ["KEY_LEFTMETA", "KEY_D"] }
left = { type = "keys", keys = ["KEY_LEFTCTRL", "KEY_LEFTALT", "KEY_LEFT"] }
right = { type = "keys", keys = ["KEY_LEFTCTRL", "KEY_LEFTALT", "KEY_RIGHT"] }
```

On the MX Master 3S the bindable controls are `0x0052` middle, `0x0053` back, `0x0056` forward, `0x00C3` gesture button and `0x00C4` wheel-mode button. `interval` is how many thumb wheel steps make one action. A thumb wheel with neither `left` nor `right` bound is not diverted and scrolls natively (`{ inverted = true }` just inverts it). `gesture_threshold` (per device, next to `default`; default 50 raw movement units) sets how far the mouse must move while the gesture button is held to count as a swipe.

### Profiles per application

A device can behave differently in each application the user chooses. The config has a default profile and, per application, only what differs from it:

```toml
[devices.12345678.apps."org.gnome.Terminal.desktop"]
name = "Terminal"

[devices.12345678.apps."org.gnome.Terminal.desktop".settings]
dpi = 800

[devices.12345678.apps."org.gnome.Terminal.desktop".settings.buttons."0x0053"]
type = "default"
```

The key is the application's id: its `.desktop` file id, or `wm-class:<WM_CLASS>`; `name` is what the user sees. The settings in force for an application (the effective settings) are the default profile with the application's laid over it: `thumbwheel`, `wheel` and `smartshift` are replaced whole, `buttons` per control. `default` in an application profile means the factory behaviour of that control in that application, and is kept only where the default profile binds the control. Whatever equals the default profile is dropped when a profile is saved through the service, and a missing button equals `default`; a change of the default profile does not touch the stored differences. An application with no profile, no application in front, and one the daemon is not told of get the default profile. `gesture_threshold` is one per device. An import or export carries the profiles; `ImportSettings` with `replace` makes the file's profiles the device's, without it the file's profile of an application wins and the others stay, and profiles whose id or name is outside the limits below are left out of the file. `commands` and key sequences in a profile are shown to the user like those of the default one (see `ImportSettings`).

`AddApp(id, app, name)` (`s`, `s`, `s`) adds the profile of `app` to the device `id`, with no differences, or renames it when it is there. `RemoveApp(id, app)` removes it. `SetAppSettings(id, app, json)` takes the same overlay as `SetSettings`, lays it over the effective settings of that application, checks the result with the same rules (the same errors) and saves only what differs from the default profile. An application with no profile is refused with `Invalid("no profile for this app")`. `ResetAppSettings(id, app, fields)` (`s`, `s`, `as`) takes the named fields out of the application's stored settings, in one step, so that it follows the default profile again for them: `dpi`, `smartshift`, `wheel`, `thumbwheel`, and `buttons` (all of the buttons). An empty list or an unknown name is refused with `Invalid`, an application with no profile as above, and nothing is saved. A field that is not stored is no error; when nothing changes nothing is written and the mouse is left alone. The profile stays, also with no differences. When the application is in front the mouse gets the default profile's value, or the value it had before a profile set it where the default manages nothing. An id or a name of 0 or over 255 characters, or with control characters, and a 65th profile of a device are refused with `Invalid`. All of them signal `DeviceChanged`; the device is asked to apply only when its effective settings for the application in front change.

`LastApp()` (`s`) returns the application that was in front last, other than Hidra itself (`io.github.giorgiomedico.Hidra.desktop`) and other than none, or `""` when there has been none since `hidrad` started. It is kept in memory only. The app offers it first when the user adds a profile, so a program that has no `.desktop` file (`wm-class:<WM_CLASS>`) can be added: use it, come back to Hidra, add.

The application in front is told to the daemon in memory (`State::set_active_app`); it is not saved. When it changes, each online device whose effective settings differ between the old and the new application switches. A switch is a short setup on the same thread as the others: it waits 150 ms for the focus to settle (a burst of changes ends on the last one), then until no button of that mouse is held, so a key held by a button is not cut and a gesture does not change meaning half way (it waits as long as a button is held, however long; a button pressed after it was cleared to start goes up as soon as the new bindings no longer divert its control), and then writes only what differs from what the last setup or switch wrote: the DPI, SmartShift and wheel when they differ, and the controls and thumb wheel whose reporting differs. It does not read the mouse for that, so what a button changed for the moment (a DPI cycle, a SmartShift toggle) is left alone unless the two profiles differ in that field. A save, a reconnect, a failed write and the arrival of the virtual input device make the full setup run again; what failed to be written is never taken as written. On a simulated MX Master 3S a switch between two profiles that differ in the DPI and two controls sends 3 requests, a full setup after a save 26, and one after a reconnect 65. A stop undoes the diversion of every divertable control, whatever profile bound it.

A field that the application's profile manages and the default profile does not (a DPI in the profile only, say) cannot go back to a value the config has. Before the first profile writes it, `hidrad` reads the mouse's value, in a switch and also in a full setup (a reconnect after the application came to the front while the mouse was offline, or the retry of a switch), and leaving the application writes it back; the thumb wheel's direction is treated the same way. A field that cannot be read is not written, the setup is reported incomplete and tried again. The value is kept for the device while the receiver is there, across a reconnect and a full setup, and is forgotten once it is written back or when the default profile starts to manage the field; a mouse in free spin has no SmartShift value to go back to, so SmartShift is left as the profile set it. `hidrad` also remembers which fields it has set from a profile and not put back, and never takes such a value for one to go back to. That memory is lost when `hidrad` stops: if it starts, or the mouse is set up from nothing, while such an application is in front, or a profile value was left on the mouse by the run before, nothing is known to go back to and the value stays until the user chooses one. A control that refuses a write for good is remembered with what was written to it, so a switch is not followed by a full setup at each entry. A value of a profile that the mouse cannot take is skipped and listed in `errors` as `apps.<app id>.<field>: ...`; the default profile's value is used for that field.

#### The GNOME Shell extension

`hidrad` learns which application is in front from a small GNOME Shell extension, `hidra@hidra-project` (`gnome-extension/`). While it is enabled it owns the session bus name `io.github.giorgiomedico.Hidra.Shell` and serves the object `/io/github/giorgiomedico/Hidra/Shell`, interface `io.github.giorgiomedico.HidraShell1`, with one read-only property, `ActiveApp` (`s`), and `PropertiesChanged` when it changes. The value is the `.desktop` file id of the application in front (`org.gnome.Terminal.desktop`), `wm-class:<WM_CLASS>` for a window that has no `.desktop` file, and `""` for the desktop and the shell itself; opening the overview changes nothing. It is published only when the value changes. The extension publishes nothing else, logs nothing, and has no `session-modes`, so it is disabled on the lock screen, where the default profile applies.

`hidrad` follows the name: it subscribes to the owner of the name and to `PropertiesChanged` first, then reads the owner and the property, and treats a signal as true only from the unique name that owns the name. It never starts anything: if the extension is not there (not installed, not enabled, disabled, the shell restarting) the application in front is none and the default profile applies; the daemon reads the value again when the name comes back, and a restarted `hidrad` reads the current one. Every change is passed on at once; the switch waits for the focus to settle (above).

The package installs the extension but does not enable it. After installing, log out and in (GNOME on Wayland finds new extensions only when the shell starts), then enable it in the Extensions app or with `gnome-extensions enable hidra@hidra-project`. From source, copy the folder into `~/.local/share/gnome-shell/extensions/`. The extension declares GNOME Shell 46 to 50, uses nothing that differs between them, and was tried on 50 only. Nothing follows the focus on desktops other than GNOME: there the default profile always applies.

To try the extension without touching your session, run `gnome-shell --wayland --headless --virtual-monitor 1280x720` inside a private `dbus-run-session --config-file=<a session bus config with no servicedir>` with a temporary `HOME`, `XDG_*` directories and `GSETTINGS_BACKEND=keyfile`, and read the property with `busctl --user get-property io.github.giorgiomedico.Hidra.Shell /io/github/giorgiomedico/Hidra/Shell io.github.giorgiomedico.HidraShell1 ActiveApp`. The follower has a test against a fake extension, ignored by default: it needs the same kind of private bus (the test says how).

### Actions

Each binding has a `type`:

| type | fields | what it does |
|---|---|---|
| `default` | none | factory behaviour (also unbinds, see below) |
| `keys` | `keys` | presses the keys, holds them while the button is held |
| `command` | `command` | runs `sh -c`, detached |
| `scroll` | `vertical`, `horizontal` | scrolls that many notches (positive is up/right) |
| `dpi` | `dpi` | sets the DPI |
| `dpi_cycle` | `values` | next value above the current DPI, wrapping |
| `smartshift_toggle` | none | switches between SmartShift with its threshold and a wheel that always ratchets |
| `host` | `host` | switches to Easy-Switch host 1, 2 or 3 |
| `sequence` | `steps` (each `delay_ms`, `action`) | runs the steps in order |
| `gestures` | `preset`, `none`, `up`, `down`, `left`, `right` | swipe actions, see below |
| `pan` | none | moving the mouse while the button is held scrolls |
| `zoom` | none | moving the mouse up/down while the button is held zooms (Ctrl + scroll) |

What `dpi`, `dpi_cycle` and `smartshift_toggle` change is temporary: it is not saved, and the saved settings come back when the mouse reconnects, `hidrad` starts or a setting is changed. The value chosen in the app is the one to return to.

`gestures`, `pan` and `zoom` need a control that reports raw movement (all the bindable ones on the MX Master 3S do). `none` is the action for a click without a swipe. A `preset` fills the directions you leave out, so a preset with one direction set is a customised preset:

| preset | click | up | down | left | right |
|---|---|---|---|---|---|
| `media` | `KEY_PLAYPAUSE` | `KEY_VOLUMEUP` | `KEY_VOLUMEDOWN` | `KEY_PREVIOUSSONG` | `KEY_NEXTSONG` |
| `desktop_nav` | `KEY_LEFTMETA` | `KEY_LEFTMETA` | `KEY_LEFTMETA`+`KEY_D` | `KEY_LEFTCTRL`+`KEY_LEFTALT`+`KEY_LEFT` | `KEY_LEFTCTRL`+`KEY_LEFTALT`+`KEY_RIGHT` |
| `app_nav` | `KEY_LEFTALT`+`KEY_TAB` | `KEY_LEFTCTRL`+`KEY_PAGEUP` | `KEY_LEFTCTRL`+`KEY_PAGEDOWN` | `KEY_LEFTALT`+`KEY_LEFT` | `KEY_LEFTALT`+`KEY_RIGHT` |
| `zoom` | `KEY_LEFTCTRL`+`KEY_0` | `KEY_LEFTCTRL`+`KEY_KPPLUS` | `KEY_LEFTCTRL`+`KEY_KPMINUS` | none | none |

The presets use the GNOME shortcuts.

### Changing bindings over D-Bus

`SetSettings` merges `buttons` per control, so you can bind or unbind one button without sending the rest; send `{"type":"default"}` to unbind (the control is removed from the saved settings). Saved bindings the device cannot take (for example a hand-edited `"0x0050"`) are dropped by the next `SetSettings` and listed in `errors`, so a bad file never blocks changes. The merge rules are in "Running the service from source" above. For example:

```
busctl --user call io.github.giorgiomedico.Hidra.Daemon /io/github/giorgiomedico/Hidra io.github.giorgiomedico.Hidra1 SetSettings ss <id> '{"buttons":{"0x0053":{"type":"keys","keys":["KEY_LEFTALT","KEY_LEFT"]}}}'
```

A bad binding (unknown key name, a control that cannot be diverted, gestures on a control without raw movement, `host = 9`) is skipped with a log line and listed in the device's `errors`; the rest is applied and the config file is not rewritten.

### Receivers, pairing and Easy-Switch over D-Bus

`ListReceivers`, pairing and unpairing are for Logi Bolt receivers only; `SwitchChannel` works for a mouse connected by Bluetooth too. Every JSON below is snake_case; a program that knows only the older fields still works, because the new fields are left out when they have no value.

| call | what it does |
|---|---|
| `ListReceivers() -> s` | JSON array of `{id, slots, devices: [{slot, id, name, kind, online}]}`: the receivers whose list was read. `slots` is 6; the receiver's `id` is what the other calls take as `receiver`, and a device's `id` is its unit id, as in `ListDevices`; `kind` is `keyboard`, `mouse`, `numpad`, `trackball`, `touchpad` or `other`. One device can fill several slots (a mouse paired on two of its Easy-Switch channels has two slots with the same unit id and name): there is a row for each, and only the one it is connected through is `online` |
| `StartPairing(receiver s)` | opens the one pairing session of the service on that receiver |
| `GetPairing() -> s` | JSON of the session, below |
| `ChooseDevice(key q)` | pairs the device with that `key` from the list of the session |
| `CancelPairing()` | ends the session on the receiver, or clears the result of the last one; never fails |
| `Unpair(receiver s, slot y, id s)` | removes the device with unit id `id` from `slot`, only if it is still there; another slot with the same id stays |
| `SwitchChannel(id s, channel y)` | sends the mouse to Easy-Switch channel `channel` (1 to 3); it leaves this computer |

Signals: `PairingChanged()` when `GetPairing` has a new answer, `ReceiversChanged()` when `ListReceivers` has one. `DeviceChanged(id)` also goes out when a device's `paired` turns true or false.

`GetPairing` answers one of these, with `state` as the tag:

| `state` | other fields |
|---|---|
| `idle` | none |
| `searching` | `found`: `[{key, name, kind}]`. `key` is Hidra's own number for the device, good only within this session; `name` can be empty |
| `connecting` | `name` |
| `passkey` | `name`, `digits` (a keyboard types them and presses Enter, otherwise `null`), `clicks` (a mouse: a list of `"left"` and `"right"` to click in order), `pressed` (how many of them the receiver has seen) |
| `done` | `id` (the unit id, as in the list), `name` |
| `failed` | `reason`: `timeout`, `failed`, `full`, `no-receiver` or `gone` |

A `done` or `failed` stays until the next `StartPairing` or `CancelPairing`. The search lasts 30 s, and the whole session is cut off after 35 s of discovery or 60 s of silence while pairing.

Errors are the usual ones. `Invalid("busy")`: a session is under way, anywhere in the service, so `StartPairing` and `Unpair` wait for it to end. `Invalid("full")`: the receiver lists 6 devices. `UnknownDevice`: no such receiver or device. `Invalid`: a slot outside 1 to 6, something that is not a unit id, a slot that holds another device or none (nothing is written), or a channel that is out of range, empty or the current one. `Io`: the receiver or the device did not answer in time.

`Unpair` and `SwitchChannel` answer when the write was done or refused, after 5 s at most, and do not hold up other calls meanwhile. They never write twice, and not at all once the caller has stopped waiting (the answer is then `Io`). `Unpair` answers after the list it read is in the service: `ListReceivers` right after it shows the result. A refusal (the slot is empty or holds another device) also reads the list again, because the list the caller saw was old. If `Unpair` ends in `Io`, it is not known whether the device is gone: read `ListReceivers`, the list is what tells. `Unpair` releases the buttons of that device, forgets what was queued for it and marks it offline; its saved settings stay. `SwitchChannel` only sends the request: it answers `Ok` before the device has left, so `ListDevices` right after may still show it online until the receiver reports the link down. A mouse connected by Bluetooth has its channels too: its node goes away as it leaves, which is no error.

`DeviceView.paired` is `true` when a receiver's list has the device, in any slot; `false` only when the user removed the device in Hidra (an `Unpair` through the service that left no slot with its id on any receiver present) and no list has it; otherwise it is left out. So a device whose receiver is not plugged in, that was paired outside Hidra or that came through no receiver is not `false`. The removal is kept in the config (`removed = true` under the device, written only when set, and not carried by an export or an import) so it survives a restart; it ends when a list has the device or the device comes online, and with a read-only config it lasts until the service stops. An `Unpair` that ended in `Io` counts as a removal if the next list read of that receiver lacks the device. `removed` is not part of the settings: `UndoImport` keeps the device's current value. `caps.channels` is `{current, channels: [{name, paired}]}`, numbered from 1 like the `host` action, and is left out when the mouse has no Easy-Switch or could not be read.

### Safety

- Left and right click are never diverted, and the cursor is never diverted, except for the raw movement of a gesture/pan/zoom button while it is held.
- At every start, and every time the mouse reconnects, hidrad writes the diversion state of every divertable control, so anything left diverted by logid, Solaar or a crashed hidrad is undone.
- SIGTERM and SIGINT (for example `systemctl --user stop hidrad`) undo the diversion of every online device before exit, within 3 s. Held keys are released at once.
- Setting a device up (at start, at a reconnect, after a change) does not hold up the buttons, not even those of the device itself: the old bindings work until all of the new ones take over.
- Held keys are released on button release, when the link drops, on shutdown and if the worker panics.
- `kill -9` cannot be handled: bound buttons stay dead (the mouse still moves and clicks left and right) until hidrad starts again, which systemd does within about 2 s. A power cycle of the mouse also clears diversion.
- Without access to `/dev/uinput`, hidrad logs one line naming it and diverts nothing, so every button keeps its factory behaviour until the access is there (it tries again every second). The third line of `data/udev/70-hidra.rules` (`KERNEL=="uinput"`) grants that access, also while the kernel module is not loaded yet (`static_node`); hidrad creates a virtual device named `Hidra virtual input`.

### Debugging input

`HIDRA_TRACE_INPUT=1 hidrad` logs every input event with a millisecond timestamp, every resulting action and how long it took to handle. Handling over 10 ms is logged without it.

Measured on an MX Master 3S: the thumb wheel reports a negative rotation when turned right, and handling a report took at most 0.3 ms in the worst case.

## Known limits

- A device that stops answering while it is being set up can use up the 3 s that a stop has, so the diversion is not undone everywhere. The next start of `hidrad` clears it.
- While a device does not answer (2 s for each request), changes and DPI, SmartShift and host actions for the other devices on the same receiver wait. Keys and scrolling do not.
- Profiles per application follow the focus only on GNOME Shell with the extension enabled (tried on 50 only); elsewhere, and on the lock screen, the default profile applies.
- A few applications have a window that does not match their `.desktop` file; a profile added from the list of installed applications never applies to them. Use the application, go back to Hidra and add it from `Last used`.
- A profile switch waits for every button of the mouse to be up, however long that takes, and a DPI that only a profile manages is not put back after a restart of `hidrad` (see "Profiles per application").
- If the mouse changes connection (receiver to Bluetooth, or back) while an application with a profile is in front, a value that only the profile sets, such as the DPI, can stay after you leave the application.
- A `sequence` holds up the DPI, SmartShift, host, command and sequence actions that come after it until it ends.
- The receiver is asked only once to report reconnects. If it does not answer then, reconnects can go unnoticed until it is plugged in again or `hidrad` restarts.
- Pairing is for Logi Bolt receivers; there is one session at a time in the whole service. It was written from the documented registers. Removing and pairing an MX Master 3S has been tried on one real receiver; a keyboard, with its passkey, has not.
- A receiver that does not answer holds up the requests that wait behind it: a DPI, SmartShift or host action, and a device's setup, for 2 s each. Key and scroll actions do not wait.
- Stopping the service in the middle of a pairing, or right after a cancel, closes it on the receiver too, but the undo of the diversions comes first and does not wait for it. A request to the receiver that is under way (a receiver that does not answer) holds the channel for 2 s at most, so the undo starts within 2 s of the stop whatever the receiver does; the cancel is written without waiting for an answer, and the stop waits for it only until 2.5 s are over. A receiver that was not closed closes by its own timeout.
- A receiver that does not answer the first read at start is asked again 3 times, 2 s apart (a read that is under way does not count as one).
- A list that shows a slot as empty never takes a device that is online or being set up: the receiver can list a device a moment after its link-up. A device goes when it is unpaired through the service, when its link goes down (or the receiver says it was unpaired, which also makes the list be read once), or when the list has another unit id in its slot; it is taken offline only through the slot and the receiver it is in (each receiver's worker has an id kept with the device), so a device that changed channel to another slot of the same receiver stays online, whichever link notice comes first, and unpairing the slot it is not in changes nothing for it. When the one that had it last lets go and another receiver, or a Bluetooth node, still has it, that one gets it back and sets it up again. A device that goes offline while the list lacks it makes the list be read. A device the list has as connected and the service knows nothing of is set up when a list is read, once for each read. 
- If the receiver lists another unit id for a device than the device gives, the device is set up once more, then left working and online; one line is logged.
- A config file that is a link into a read-only place (made by home-manager, for example) cannot be saved: Hidra keeps the link and does not replace it.
- A receiver plugged in, or a mouse that connects by Bluetooth, is found by a watch on `/dev` (inotify), a moment after its node appears. `hidrad` also looks every 30 s in case a change went unnoticed; every second for 5 s after a change, while a node or `/dev/uinput` cannot be opened, and when `/dev` cannot be watched.
- Bluetooth has been tried on one real MX Master 3S only (kernel 7.0, BlueZ 5.85). Only the MX Master 3S is covered by the udev rule.
- By Bluetooth the kernel's Logitech driver turns the wheel's high resolution on at each connection and divides what the wheel sends, so `hidrad` always writes it on there. The driver also writes the normal scroll direction: if it does so after `hidrad`, an inverted direction is lost until the next setup.
- By Bluetooth `hidrad` takes a mouse as connected as long as its node is there: it counts on the system removing the node when the mouse disconnects. BlueZ 5.73 to 5.76 keep the node while the mouse sleeps, so a held key can stay down until it wakes.
- The packages are not signed. `SHA256SUMS` only shows that a download is complete.
