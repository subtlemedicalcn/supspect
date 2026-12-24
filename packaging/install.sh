#!/bin/sh
# Install the Subtle Native Core from this offline bundle.
# Usage: sudo ./install.sh [--cpu|--cuda]
# Without an option it installs the CUDA build only on a machine with a working NVIDIA GPU and TPM 2.0,
# because GPU use requires TPM 2.0; any other machine gets the CPU build.
set -eu
cd "$(dirname "$0")"

[ "$(id -u)" = 0 ] || { echo "install.sh: run as root (sudo ./install.sh)" >&2; exit 1; }

echo "Checking the bundle"
sha256sum -c --quiet SHA256SUMS
keyring=/usr/share/keyrings/subtle-archive-keyring.gpg
if [ -f SHA256SUMS.asc ] && [ -f "$keyring" ]; then
    gpgv --keyring "$keyring" SHA256SUMS.asc SHA256SUMS
else
    echo "warning: signature not checked; compare SHA256SUMS with the release record before going on" >&2
fi

has_tpm2() {
    [ "$(cat /sys/class/tpm/tpm0/tpm_version_major 2>/dev/null)" = 2 ] || [ -e /dev/tpmrm0 ]
}

variant=${1:-auto}
case $variant in
--cpu) variant=cpu ;;
--cuda)
    variant=cuda
    has_tpm2 || { echo "install.sh: the CUDA build requires TPM 2.0, and none was found" >&2; exit 1; }
    ;;
auto)
    if nvidia-smi -L >/dev/null 2>&1 && has_tpm2; then variant=cuda; else variant=cpu; fi
    ;;
*) echo "usage: sudo ./install.sh [--cpu|--cuda]" >&2; exit 2 ;;
esac

if [ "$variant" = cuda ]; then service=$(ls debs/subtle-native-cuda_*.deb); else service=$(ls debs/subtle-native_*.deb); fi
echo "Installing the $variant build: $service"
# shellcheck disable=SC2046
apt-get install -y "./$service" $(ls debs/subtle-native-model-*.deb 2>/dev/null | sed 's|^|./|')

echo "Checking the hardware"
if [ "$variant" = cuda ]; then
    subtle-native site-check --hardware-only || true
else
    subtle-native site-check --hardware-only --no-gpu || true
fi
echo "Next: write /etc/subtle/native/config.toml from /opt/subtle/native/share/config.example.toml, run 'subtle-native site-check', then 'systemctl start subtle-native'."
