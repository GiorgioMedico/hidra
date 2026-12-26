#!/bin/sh
# As root, after an installation or an upgrade. The arguments differ (deb: "configure [OLD]",
# rpm: 1 or 2, Arch: "NEW [OLD]") but the work does not: only units that are running are
# restarted, and after a first installation there are none. Nothing is started or enabled.
# No step may fail the installation: a chroot or a container has no systemd, udev or users,
# and a user who is logging out has no manager that answers.

export SYSTEMD_BUS_TIMEOUT=15s

# The receivers, a Bluetooth mouse and uinput already there get the rights at once, no replug.
if udevadm control --reload 2>/dev/null; then
    # A module that is not loaded has no device to trigger.
    modprobe uinput 2>/dev/null
    for node in /sys/class/hidraw/*; do
        case $(readlink -f "$node/device") in
            *:046D:C548.* | */0005:046D:B034.*) udevadm trigger "$node" ;;
        esac
    done
    [ -e /sys/class/misc/uinput ] && udevadm trigger /sys/class/misc/uinput
fi

for uid in $(systemctl list-units --no-legend 'user@*.service' 2>/dev/null |
    sed -n 's/.*user@\([0-9]*\)\.service.*/\1/p'); do
    systemctl --user -M "$uid@" daemon-reload 2>/dev/null
    systemctl --user -M "$uid@" try-restart hidrad.service hidra-tray.service 2>/dev/null
done
:
