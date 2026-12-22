First public version of Hidra, an app to set up Logitech mice on Linux by clicking on a picture of the mouse. No configuration files, no commands.

**This is an early version.** It was tested on one computer only (Ubuntu with GNOME) with an MX Master 3S on a Logi Bolt receiver.

## Which file

| your system | file |
|---|---|
| Ubuntu 24.04 or newer, Debian 13 or newer, Linux Mint 22 or newer (not tried yet) | `.deb` |
| Fedora, openSUSE Tumbleweed | `.rpm` |
| Arch Linux | `.pkg.tar.zst` |

Open the file with your software centre, then open Hidra from the menu. For now only 64-bit Intel and AMD computers are supported.

Close Solaar or logid first if you use them: they control the same mouse. If you installed Hidra from source, [remove that version first](https://github.com/GiorgioMedico/hidra/blob/main/docs/service.md#what-the-packages-install).

`SHA256SUMS` lists the checksums of the files. Hidra is not affiliated with Logitech.
