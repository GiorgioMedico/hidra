<p align="center"><img src="data/icons/io.github.giorgiomedico.Hidra.svg" width="96" alt=""></p>
<h1 align="center">Hidra</h1>
<p align="center"><b>Set up your Logitech mouse on Linux by clicking on it.</b></p>

<p align="center"><img src="docs/images/buttons.png" width="820" alt="The Buttons page: a picture of the mouse with a label for each button and the action it does"></p>

Hidra is a free, open-source desktop app for Logitech mice. You see a picture of your mouse, click a button on it and choose what it does. It is made for people who want their mouse to work the way they like, without learning a configuration format.

- **No configuration files.** Everything is set in the app and saved for you.
- **No commands.** Everyday use never needs a terminal.
- **Changes apply at once.** Pick an action and the button does it.
- **Local and private.** No account, no cloud, no telemetry.

## What it does

- **Buttons and thumb wheel:** shortcuts, media keys, commands, scrolling, DPI, sequences of actions.
- **Gesture button:** five actions on one button, ready-made presets, pan and zoom.
- **Pointer and scrolling:** DPI, SmartShift, scroll direction and resolution.
- **Profiles per application (experimental):** a bar at the top of the Buttons and Pointer pages lets you give the mouse other buttons, speed and scrolling in the applications you choose; the mouse switches by itself when you change window. It works on GNOME only for now, and the app tells you if the extension that follows the window is not turned on yet. The switching has not been tried in daily use yet: please report what does not work.
- **Battery:** the level in the app and in the top bar, and a notification when it is low.
- **Add and remove devices:** pair a mouse or keyboard with the Logi Bolt receiver and remove one you no longer use, from the app. Tried with a mouse; a keyboard has not been tried yet.
- **Easy-Switch:** see the computers a mouse is connected to and send it to another one.
- **Settings file:** export all settings to a file and import them on this or another computer, merged or replacing; commands in a file are shown before anything is saved. The settings of logiops (`logid.cfg`) can be imported too.
- **Languages:** English, German, Spanish, French and Italian. Native speakers: corrections are welcome.

<p align="center">
<img src="docs/images/gestures.png" width="410" alt="The panel of the gesture button, with presets and modes next to the mouse">
<img src="docs/images/pointer.png" width="410" alt="The Pointer and scrolling page, with pointer speed and wheel settings">
</p>

## Install

**This is an early version**, tested on one computer only.

1. Download the file for your system from the [releases page](https://github.com/GiorgioMedico/hidra/releases). For now only 64-bit Intel and AMD computers are supported.
2. Double-click it to install it with your software centre, or run one command in the folder of the download:

   | your system | file | command |
   |---|---|---|
   | Ubuntu 24.04, Debian 13, or newer | `.deb` | `sudo apt install ./hidra_*_amd64.deb` |
   | Fedora | `.rpm` | `sudo dnf install ./hidra-*.x86_64.rpm` |
   | openSUSE Tumbleweed | `.rpm` | `sudo zypper install --allow-unsigned-rpm ./hidra-*.x86_64.rpm` |
   | Arch Linux | `.pkg.tar.zst` | `sudo pacman -U ./hidra-*-x86_64.pkg.tar.zst` (no double click) |

3. Open Hidra from the menu. It starts what it needs by itself.

To check a download, put `SHA256SUMS` in the same folder and run `sha256sum --check --ignore-missing SHA256SUMS`. You can also [build Hidra from source](docs/service.md).

Next: more devices (MX Keys S first).

## Supported devices

The MX Master 3S, on a Logi Bolt receiver or connected by Bluetooth in the system settings. Developed and tested on Ubuntu with GNOME on Wayland, mostly with the receiver: Bluetooth is newer and less tried. Other devices are welcome: the picture and the button positions live in a small folder under `devices/`, and the features are read from the mouse itself.

## Good to know

Hidra replaces logiops (`logid`) and Solaar for the mouse it manages. Do not run them together: they write the same settings, and the mouse ends up with whatever was written last.

Coming from logiops? While `/etc/logid.cfg` is there, the main menu has **Import from logiops**. It brings over what Hidra can do the same way and lists the rest before anything is saved.

By Bluetooth the system takes care of the high resolution of the wheel, so it cannot be turned off there.

Installing Hidra lets the programs you run read the devices on your Logi Bolt receiver (also what you type on a keyboard paired with it) and an MX Master 3S connected by Bluetooth, and send keys and clicks. Remapping buttons needs both. Other tools of this kind do the same.

## For developers

Hidra is written in Rust: `crates/hidpp` (the HID++ protocol), `crates/hidra-daemon` (the service), `crates/hidra-gui` (the app), `crates/hidra-tray` (the top bar icon), `crates/hidra-config` (shared types and translations) and `crates/hidra-cli` (`hidractl`, for diagnostics); `gnome-extension` is a small GNOME Shell extension that tells the service which application is in front. The app only talks to the service, over D-Bus.

- [The service: running it from source, D-Bus interface, settings format, debugging](docs/service.md)

## Contributing

Bug reports, devices, translations and code are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md).

## Credits

Hidra builds on the protocol knowledge documented by these projects:

- [Solaar](https://github.com/pwr-Solaar/Solaar) (GPL-2.0-or-later)
- [logiops](https://github.com/PixlOne/logiops) (GPL-3.0)

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).

Hidra is not affiliated with Logitech.
