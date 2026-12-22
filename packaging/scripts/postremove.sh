#!/bin/sh
# As root, after a removal; deb and rpm run it during an upgrade too, where it does no harm.
# No step may fail the removal: a chroot or a container has no systemd, udev or users.

export SYSTEMD_BUS_TIMEOUT=15s

udevadm control --reload 2>/dev/null
for uid in $(systemctl list-units --no-legend 'user@*.service' 2>/dev/null |
    sed -n 's/.*user@\([0-9]*\)\.service.*/\1/p'); do
    systemctl --user -M "$uid@" daemon-reload 2>/dev/null
done
:
