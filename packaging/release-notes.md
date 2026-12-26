Hidra is an app to set up Logitech mice on Linux by clicking on a picture of the mouse. No configuration files, no commands.

## New in 0.2.0

- **Bluetooth:** an MX Master 3S connected by Bluetooth in the system settings works too, with the same settings. It is newer and less tried than the receiver.
- **Add and remove devices** on the Logi Bolt receiver, from the app. Tried with a mouse; a keyboard has not been tried yet.
- **Easy-Switch:** see the computers a mouse is connected to and send it to another one.
- **Profiles per application (experimental):** other buttons, speed and scrolling in the applications you choose. On GNOME only, and the switching has passed the automatic tests but has not been tried in daily use yet.
- **Settings file:** export all settings and import them on this or another computer.
- **Coming from logiops?** The menu's Import from logiops brings your settings over and lists what it cannot.

**This is an early version.** It was tested on one computer only (Ubuntu with GNOME) with an MX Master 3S.

If you use profiles per application, or remove a device with Hidra, and then go back to 0.1.0, it starts from new settings, because it cannot read the file; the old file is kept beside it.

**Updating from 0.1.0?** Your settings stay. Close and reopen Hidra after the update.

**Importing a settings file:** connect the mouse to this computer once before you import. The settings you had are kept beside the new ones, in `~/.config/hidra/config.toml.before-import-*`.

## Which file

| your system | file |
|---|---|
| Ubuntu 24.04 or newer, Debian 13 or newer, Linux Mint 22 or newer (not tried yet) | `.deb` |
| Fedora, openSUSE Tumbleweed | `.rpm` |
| Arch Linux | `.pkg.tar.zst`, with `sudo pacman -U ./hidra-*-x86_64.pkg.tar.zst` |

Open the file with your software centre, then open Hidra from the menu. On Arch, and where a double click does not work, use the command [for your system](https://github.com/GiorgioMedico/hidra#install). For now only 64-bit Intel and AMD computers are supported.

Close Solaar or logid first if you use them: they control the same mouse. If you installed Hidra from source, [remove that version first](https://github.com/GiorgioMedico/hidra/blob/main/docs/service.md#what-the-packages-install).

Hidra lets the programs you run read the devices on your Logi Bolt receiver (also what you type on a keyboard paired with it) and an MX Master 3S connected by Bluetooth, and send keys and clicks: remapping buttons needs both.

`SHA256SUMS` lists the checksums of the files. Hidra is not affiliated with Logitech.
