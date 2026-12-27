#!/bin/sh
# Builds target/deb/wasabi_<version>_<arch>.deb from the current source. Run from the project folder.
set -eu
name=$(sed -n 's/^name = "\(.*\)"/\1/p' Cargo.toml | head -n1)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
arch=$(dpkg --print-architecture)
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target/deb}"
cargo build --release --locked
root="$CARGO_TARGET_DIR/pkg"
rm -rf "$root"
install -D -m 0755 "$CARGO_TARGET_DIR/release/$name" "$root/usr/bin/wasabi"
install -D -m 0644 packaging/wasabi.service "$root/usr/lib/systemd/user/wasabi.service"
install -D -m 0644 config.toml "$root/usr/share/wasabi/config.toml"
for f in languages/*.toml; do install -D -m 0644 "$f" "$root/usr/share/wasabi/$f"; done
for f in $(find images -type f 2>/dev/null); do install -D -m 0644 "$f" "$root/usr/share/wasabi/$f"; done
install -D -m 0644 /dev/stdin "$root/usr/share/doc/wasabi/copyright" <<'COPY'
Files: *
Copyright: the wasabi authors
License: MPL-2.0
 This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
 See https://mozilla.org/MPL/2.0/
COPY
install -D -m 0755 packaging/postinst "$root/DEBIAN/postinst"
size=$(du -sk "$root" | cut -f1)
cat > "$root/DEBIAN/control" <<CONTROL
Package: wasabi
Version: $version
Architecture: $arch
Maintainer: wasabi maintainers <root@localhost>
Installed-Size: $size
Depends: libc6, systemd, systemd-container, dbus-user-session, podman, uidmap, passwd, sudo
Section: utils
Priority: optional
Description: Code runner that sandboxes every request with gVisor
 Runs each request in an ephemeral gVisor container under rootless Podman.
 gVisor (runsc) is not in Debian: install it separately, then run 'wasabi setup'.
CONTROL
dpkg-deb --root-owner-group -Zxz --build "$root" "$CARGO_TARGET_DIR/wasabi_${version}_${arch}.deb"
echo "built $CARGO_TARGET_DIR/wasabi_${version}_${arch}.deb"
