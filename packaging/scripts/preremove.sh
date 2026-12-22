#!/bin/sh
# As root, before a removal; deb and rpm run it before an upgrade too, where the services go
# on (postinstall.sh restarts them). deb: "remove" or "upgrade NEW"; rpm: 0 or 1; Arch: "OLD".
# No step may fail the removal: a chroot or a container has no systemd or users.

export SYSTEMD_BUS_TIMEOUT=15s

case $1 in
    upgrade | failed-upgrade | deconfigure | 1) ;;
    *)
        for uid in $(systemctl list-units --no-legend 'user@*.service' 2>/dev/null |
            sed -n 's/.*user@\([0-9]*\)\.service.*/\1/p'); do
            systemctl --user -M "$uid@" disable --now hidrad.service hidra-tray.service
        done
        ;;
esac
:
