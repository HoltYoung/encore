#!/bin/bash
# Build Encore on the rig and install it here, leaving this laptop alone.
# The container is capped, keeps build files in memory, and is removed after.
# Docker's AppArmor profile stops cargo from starting the compiler on that machine,
# so it is off for this one container.
set -euo pipefail
cd "$(dirname "$0")"
name=encore-build-$$
rig() { ssh -o BatchMode=yes rig "$@"; }
if [ "$(rig uname -m)" != "$(uname -m)" ]; then
  echo "The rig has another kind of processor, so what it builds won't run here. Build on this computer instead; see the README." >&2
  exit 1
fi
trap 'rig docker rm -f $name >/dev/null 2>&1 || true' EXIT
rig docker run -d --name $name --cpus 4 --cpu-shares 128 --memory 6g \
  --security-opt apparmor=unconfined --tmpfs /build:exec,size=4g registry.fedoraproject.org/fedora:45 sleep 3600 >/dev/null
echo "Installing build tools in the container…"
rig docker exec $name dnf install -y -q --setopt=install_weak_deps=False \
  rust cargo gcc webkit2gtk4.1-devel alsa-lib-devel dbus-devel openssl-devel cmake >/dev/null
echo "Building…"
tar cz --exclude=./target --exclude=./.git . | rig docker exec -i $name tar xz -C /build
rig docker exec -w /build -e CARGO_HOME=/build/.cargo $name cargo build --release
rig docker exec $name cat /build/target/release/encore > dist/encore.new
./install.sh dist/encore.new
rm -f dist/encore.new
