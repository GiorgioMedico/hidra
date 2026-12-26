First public version of Hidra, an app to set up Logitech mice on Linux by clicking on a picture of the mouse. No configuration files, no commands.

**Coming from logiops?** The menu's Import from logiops brings your settings over and lists what it cannot.

**This is an early version.** It was tested on one computer only (Ubuntu with GNOME) with an MX Master 3S on a Logi Bolt receiver.

**Bluetooth:** an MX Master 3S connected by Bluetooth in the system settings works too, with the same settings. It has passed the automatic tests but has not been tried on a real mouse yet.

**Profiles per application are experimental:** they work on GNOME only, and the switching has passed the automatic tests but has not been tried in daily use yet.

If you use profiles per application, or remove a device with Hidra, and then go back to 0.1.0, it starts from new settings, because it cannot read the file; the old file is kept beside it.

## Which file

| your system | file |
|---|---|
| Ubuntu 24.04 or newer, Debian 13 or newer, Linux Mint 22 or newer (not tried yet) | `.deb` |
| Fedora, openSUSE Tumbleweed | `.rpm` |
| Arch Linux | `.pkg.tar.zst`, with `sudo pacman -U ./hidra-*-x86_64.pkg.tar.zst` |

Open the file with your software centre, then open Hidra from the menu. On Arch, and where a double click does not work, use the command [for your system](https://github.com/GiorgioMedico/hidra#install). For now only 64-bit Intel and AMD computers are supported.

Close Solaar or logid first if you use them: they control the same mouse. If you installed Hidra from source, [remove that version first](https://github.com/GiorgioMedico/hidra/blob/main/docs/service.md#what-the-packages-install).

Hidra lets the programs you run read the devices on your Logi Bolt receiver and an MX Master 3S connected by Bluetooth, and send keys and clicks: remapping buttons needs both.

`SHA256SUMS` lists the checksums of the files. Hidra is not affiliated with Logitech.
