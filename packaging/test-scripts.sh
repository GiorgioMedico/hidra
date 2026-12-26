#!/bin/sh
# Tests the package scripts with stubs for systemctl, udevadm and modprobe: nothing real is
# called. Also the licence check of third-party.py. "--write" makes hidra.install, the same
# scripts in the form PKGBUILD needs.
set -eu
cd "$(dirname "$0")"

arch_install() {
    echo "# Made by test-scripts.sh --write from scripts/: do not edit."
    for pair in post_install:postinstall pre_remove:preremove post_remove:postremove; do
        printf '\n%s() {\n' "${pair%:*}"
        sed 1d "scripts/${pair#*:}.sh"
        echo '}'
    done
    # shellcheck disable=SC2016 # expanded by pacman's shell
    printf '\npost_upgrade() {\n    post_install "$@"\n}\n'
}

if [ "${1:-}" = --write ]; then
    arch_install > hidra.install
    exit
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
python3 -Bm doctest third-party.py
arch_install | diff - hidra.install || { echo "run packaging/test-scripts.sh --write"; exit 1; }

# A /sys with one Bolt receiver, one Unifying receiver, a device of another maker and the
# MX Master 3S by Bluetooth.
mkdir -p "$tmp/tools" "$tmp/stubs" "$tmp/broken" "$tmp/sys/class/misc/uinput"
for id in 0:0003:06CB:C548 1:0003:046D:C548 2:0003:046D:C52B 3:0005:046D:B034; do
    device=$tmp/sys/devices/${id#*:}.000${id%%:*}
    mkdir -p "$device" "$tmp/sys/class/hidraw/hidraw${id%%:*}"
    ln -s "$device" "$tmp/sys/class/hidraw/hidraw${id%%:*}/device"
done
for tool in sed readlink; do ln -s "$(command -v $tool)" "$tmp/tools/"; done
for name in systemctl udevadm modprobe; do
    cat > "$tmp/stubs/$name" <<STUB
#!/bin/sh
echo "$name \$*" >> "$tmp/log"
case "\$*" in list-units*)
    echo "  user@1000.service loaded active running User Manager for UID 1000"
    echo "  user@1001.service loaded active running User Manager for UID 1001" ;;
esac
STUB
    cat > "$tmp/broken/$name" <<STUB
#!/bin/sh
echo "$name \$*" >> "$tmp/log"
exit 1
STUB
done
chmod +x "$tmp"/stubs/* "$tmp"/broken/*
for script in scripts/*.sh hidra.install; do
    sed "s|/sys/|$tmp/sys/|g" "$script" > "$tmp/$(basename "$script")"
done

# run COMMANDS SCRIPT ARGS: the calls it made, without the listing of users.
run() {
    commands=$1 script=$2
    shift 2
    : > "$tmp/log"
    env -i PATH="$tmp/$commands:$tmp/tools" /bin/sh -c "$script" sh "$@" || {
        echo "FAIL: $script $* ended with an error"
        exit 1
    }
    while read -r call; do
        case $call in *list-units*) ;; *) echo "$call" ;; esac
    done < "$tmp/log"
}

check() {
    [ "$2" = "$3" ] || { printf 'FAIL: %s\n--- want\n%s\n--- got\n%s\n' "$1" "$2" "$3"; exit 1; }
    echo "ok: $1"
}

installed="udevadm control --reload
modprobe uinput
udevadm trigger $tmp/sys/class/hidraw/hidraw1
udevadm trigger $tmp/sys/class/hidraw/hidraw3
udevadm trigger $tmp/sys/class/misc/uinput
systemctl --user -M 1000@ daemon-reload
systemctl --user -M 1000@ try-restart hidrad.service hidra-tray.service
systemctl --user -M 1001@ daemon-reload
systemctl --user -M 1001@ try-restart hidrad.service hidra-tray.service"
stopped="systemctl --user -M 1000@ disable --now hidrad.service hidra-tray.service
systemctl --user -M 1001@ disable --now hidrad.service hidra-tray.service"
removed="udevadm control --reload
systemctl --user -M 1000@ daemon-reload
systemctl --user -M 1001@ daemon-reload"

# What each package format passes.
post=". $tmp/postinstall.sh" pre=". $tmp/preremove.sh" gone=". $tmp/postremove.sh"
arch=". $tmp/hidra.install;"
check "deb installs" "$installed" "$(run stubs "$post" configure "")"
check "deb upgrades" "$installed" "$(run stubs "$post" configure 0.1.0)"
check "rpm installs" "$installed" "$(run stubs "$post" 1)"
check "rpm upgrades" "$installed" "$(run stubs "$post" 2)"
check "Arch installs" "$installed" "$(run stubs "$arch post_install 0.1.0-1")"
check "Arch upgrades" "$installed" "$(run stubs "$arch post_upgrade 0.2.0-1 0.1.0-1")"
check "deb removes" "$stopped" "$(run stubs "$pre" remove)"
check "rpm removes" "$stopped" "$(run stubs "$pre" 0)"
check "Arch removes" "$stopped" "$(run stubs "$arch pre_remove 0.1.0-1")"
check "deb upgrade stops nothing" "" "$(run stubs "$pre" upgrade 0.2.0)"
check "rpm upgrade stops nothing" "" "$(run stubs "$pre" 1)"
check "deb is gone" "$removed" "$(run stubs "$gone" remove)"
check "rpm is gone" "$removed" "$(run stubs "$gone" 0)"
check "Arch is gone" "$removed" "$(run stubs "$arch post_remove 0.1.0-1")"

for script in "$post" "$pre" "$gone"; do
    # Without systemctl, udevadm and modprobe; then with ones that refuse everything.
    check "no commands: ${script##*/}" "" "$(run none "$script" 0 2>&1)"
    refused="udevadm control --reload"
    [ "$script" != "$pre" ] || refused=""
    check "no systemd: ${script##*/}" "$refused" "$(run broken "$script" 0 2>&1)"
done
