#!/bin/sh
# Installs a package in a clean container, checks it, upgrades it, removes it and looks for
# leftovers:
#   docker run --rm -v "$PWD:/hidra:ro" debian:13 /hidra/packaging/test-install.sh /hidra/dist/NAME.deb
# The upgrade is to the second package, of a higher version; without one, to the same package
# again: the package managers run the same scripts.
set -eu

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

[ -e /.dockerenv ] || [ -e /run/.containerenv ] || fail "only in a container: this installs and removes Hidra"
[ -f "${1:-}" ] || fail "usage: test-install.sh PACKAGE [NEWER_PACKAGE]"
id=io.github.giorgiomedico.Hidra
picture=/usr/share/hidra/devices/mx-master-3s/layout.svg
appstream=appstream
want=$("$(dirname "$0")/version.sh")

# shellcheck disable=SC1091
. /etc/os-release
echo "== $PRETTY_NAME: $1"
case $1 in
    *.deb)
        export DEBIAN_FRONTEND=noninteractive
        # The images leave out /usr/share/doc; a computer does not.
        rm -f /etc/dpkg/dpkg.cfg.d/excludes
        apt-get update -q
        tools() { apt-get install -qy --no-install-recommends "$@"; }
        python=python3
        add() { tools "$1"; }
        upgrade() { dpkg -i "$1"; }
        remove() { apt-get purge -qy hidra; }
        ;;
    *.rpm)
        if command -v zypper; then
            tools() { zypper -n install --no-recommends --allow-unsigned-rpm "$@"; }
            appstream=AppStream
            remove() { zypper -n remove hidra; }
        else
            tools() { dnf -y install --setopt=install_weak_deps=False "$@"; }
            remove() { dnf -y remove hidra; }
        fi
        python=python3
        add() { tools "$1"; }
        upgrade() { rpm -U --force --nosignature "$1"; }
        ;;
    *.pkg.tar.*)
        pacman -Syu --noconfirm
        tools() { pacman -S --noconfirm --needed "$@"; }
        python=python
        add() { pacman -U --noconfirm "$1"; }
        upgrade() { add "$1"; }
        remove() { pacman -R --noconfirm hidra; }
        ;;
    *) fail "unknown kind of package: $1" ;;
esac

check_files() {
    for file in /usr/bin/hidra /usr/bin/hidrad /usr/bin/hidra-tray /usr/bin/hidractl \
        /usr/lib/systemd/user/hidrad.service /usr/lib/systemd/user/hidra-tray.service \
        /usr/lib/udev/rules.d/70-hidra.rules \
        "/usr/share/dbus-1/services/$id.Daemon.service" \
        "/usr/share/applications/$id.desktop" "/usr/share/metainfo/$id.metainfo.xml" \
        "/usr/share/icons/hicolor/scalable/apps/$id.svg" \
        "/usr/share/icons/hicolor/symbolic/apps/$id-symbolic.svg" \
        /usr/share/gnome-shell/extensions/hidra@hidra-project/metadata.json \
        /usr/share/gnome-shell/extensions/hidra@hidra-project/extension.js \
        /usr/share/hidra/devices/mx-master-3s/device.toml \
        "$picture"; do
        [ -f "$file" ] || fail "missing: $file"
    done
    [ -n "$(find /usr/share/doc/hidra /usr/share/licenses/hidra -name THIRD-PARTY-NOTICES -size +100k 2> /dev/null)" ] ||
        fail "missing: THIRD-PARTY-NOTICES"
    [ -z "$(find /usr -iname '*hidra*' -perm /022 ! -type l)" ] || fail "files others can write"
}

check_programs() {
    for program in hidra hidrad hidra-tray hidractl; do
        libraries=$(ldd "/usr/bin/$program")
        case $libraries in *"not found"*) fail "$program: $libraries" ;; esac
        version=$("$program" --version)
        [ "$version" = "$program $want" ] || fail "$program --version: $version, not $want"
    done
    hidractl --help > /dev/null
}

# As the app does it, but without a display. Before any other tool is installed: a loader must
# come with the dependencies of the package.
check_picture() {
    "$python" - "$picture" << 'END' || fail "no loader for SVG pictures"
import ctypes, sys
lib = ctypes.CDLL("libgdk_pixbuf-2.0.so.0")
for name in "gdk_pixbuf_loader_new_with_type", "gdk_pixbuf_loader_get_pixbuf":
    getattr(lib, name).restype = ctypes.c_void_p
loader = ctypes.c_void_p(lib.gdk_pixbuf_loader_new_with_type(b"svg", None))
svg = open(sys.argv[1], "rb").read()
svg = svg[svg.index(b"<svg") :]
ok = (
    loader
    and lib.gdk_pixbuf_loader_write(loader, svg, ctypes.c_size_t(len(svg)), None)
    and lib.gdk_pixbuf_loader_close(loader, None)
    and lib.gdk_pixbuf_loader_get_pixbuf(loader)
)
sys.exit(not ok)
END
    echo "picture loaded"
}

# In place of systemctl: one user, and a list of the calls.
stub_systemctl() {
    rm -f /usr/bin/systemctl
    cat > /usr/bin/systemctl << 'END'
#!/bin/sh
echo "$*" >> /tmp/systemctl.log
case $1 in list-units) echo "user@1000.service loaded active running" ;; esac
END
    chmod +x /usr/bin/systemctl
}

called() { grep -q -- "$1" /tmp/systemctl.log; }

check_data() {
    desktop-file-validate "/usr/share/applications/$id.desktop"
    "$python" - << 'END' || fail "the extension's metadata does not match its folder"
import json, os
folder = "/usr/share/gnome-shell/extensions/hidra@hidra-project"
meta = json.load(open(folder + "/metadata.json"))
assert meta["uuid"] == os.path.basename(folder), meta["uuid"]
assert "50" in meta["shell-version"], meta["shell-version"]
END
    appstreamcli validate --no-net "/usr/share/metainfo/$id.metainfo.xml"
    if command -v systemd-analyze > /dev/null; then
        XDG_RUNTIME_DIR=$(mktemp -d) systemd-analyze --user verify \
            /usr/lib/systemd/user/hidrad.service /usr/lib/systemd/user/hidra-tray.service
        echo "units verified"
    fi
    if udevadm verify --help > /dev/null 2>&1; then
        udevadm verify --resolve-names=never /usr/lib/udev/rules.d/70-hidra.rules
    fi
}

add "$1"
tools "$python" findutils
check_files
check_programs
if command -v pacman > /dev/null; then
    [ "$(pacman -Q hidra)" = "hidra $(echo "$want" | tr -d -)-1" ] || fail "the package is $(pacman -Q hidra), not $want"
fi
check_picture
tools desktop-file-utils "$appstream"
check_data
stub_systemctl
upgrade "${2:-$1}"
check_files
called "try-restart hidrad.service" || fail "the upgrade does not restart the services"
! called "disable" || fail "the upgrade disables the services"
remove
called "disable --now hidrad.service" || fail "the removal leaves the services running"
left=$(find /usr /etc -iname '*hidra*' ! -name '*hidraw*')
[ -z "$left" ] || fail "left behind: $left"
echo "== OK: $PRETTY_NAME"
