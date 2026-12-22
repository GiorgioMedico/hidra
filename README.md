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
- **Battery:** the level in the app and in the top bar, and a notification when it is low.
- **Languages:** English, German, Spanish, French and Italian. Native speakers: corrections are welcome.

<p align="center">
<img src="docs/images/gestures.png" width="410" alt="The panel of the gesture button, with presets and modes next to the mouse">
<img src="docs/images/pointer.png" width="410" alt="The Pointer and scrolling page, with pointer speed and wheel settings">
</p>

## Status

Early development. The app works, but it has been tested on one computer only, and **there is no package to install yet**: the first release will be packages for Ubuntu, Debian, Fedora, openSUSE and Arch that set everything up, with no manual steps. Until then you can [build it from source](docs/service.md).

Next: packages, more devices (MX Keys S first), profiles per application, Logi Bolt pairing, export and import of settings.

## Supported devices

The MX Master 3S on a Logi Bolt receiver, developed and tested on Ubuntu with GNOME on Wayland. Other devices are welcome: the picture and the button positions live in a small folder under `devices/`, and the features are read from the mouse itself.

## Good to know

Hidra replaces logiops (`logid`) and Solaar for the mouse it manages. Do not run them together: they write the same settings, and the mouse ends up with whatever was written last.

Installing Hidra lets the programs you run read the devices on your Logi Bolt receiver, and send keys and clicks. Remapping buttons needs both. Other tools of this kind do the same.

## For developers

Hidra is written in Rust: `crates/hidpp` (the HID++ protocol), `crates/hidra-daemon` (the service), `crates/hidra-gui` (the app), `crates/hidra-tray` (the top bar icon), `crates/hidra-config` (shared types and translations) and `crates/hidra-cli` (`hidractl`, for diagnostics). The app only talks to the service, over D-Bus.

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
