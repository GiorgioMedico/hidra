Hidra is an app to set up Logitech mice on Linux by clicking on a picture of the mouse. No configuration files, no commands.

**This is a beta of version 1.0.** Everything planned for 1.0 is in, but it was tested on one computer only (Ubuntu with GNOME) with an MX Master 3S. Before 1.0 it needs other people: please try it and [say how it went](https://github.com/GiorgioMedico/hidra/issues), with your distribution and desktop, also when all is well.

**New in beta.4:** a security fix. A malformed message from another program of the same user could stop parts of Hidra, such as the top bar icon, until a restart ([RUSTSEC-2026-0724](https://rustsec.org/advisories/RUSTSEC-2026-0724.html), in a library Hidra uses). The icon is also lighter: it no longer wakes up while nothing changes.

**New in beta.3:** Hidra finds a mouse that wakes up, or a receiver you plug in, in about 0.2 seconds instead of up to one second, and does almost nothing while the mouse is still.

The profiles per application were tried on a real mouse: they switch with the window, but nobody has used them day after day yet.

On Arch, if you have beta.1, `pacman` says that this update is a downgrade: go on. That package called itself 1.0.0.

## What it does

- **Buttons, gestures, thumb wheel, pointer speed and scrolling**, set on a picture of the mouse.
- **Profiles per application:** other buttons, speed and scrolling in the applications you choose. On GNOME only.
- **Receiver or Bluetooth:** an MX Master 3S on a Logi Bolt receiver, or connected by Bluetooth in the system settings.
- **Add and remove devices** on the Logi Bolt receiver, from the app.
- **Easy-Switch:** see the computers a mouse is connected to and send it to another one.
- **Settings file:** export all settings and import them on this or another computer; Import from logiops brings over a `logid.cfg`.

**Not tried yet:** pairing a keyboard, sending the mouse to another computer from the app, desktops other than GNOME.

If you use profiles per application, or remove a device with Hidra, and then go back to 0.1.0, it starts from new settings, because it cannot read the file; the old file is kept beside it.

**Updating?** Your settings stay. Close and reopen Hidra after the update.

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
