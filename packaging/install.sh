#!/bin/sh
# Install the Subtle Native Core from this offline bundle.
# Usage: sudo ./install.sh [--cpu|--cuda] [--fingerprint FINGERPRINT] [--allow-unsigned]
#
# The bundle's SHA256SUMS is signed with Subtle's release key, and every file is checked against it.
# - With Subtle's keyring installed (/usr/share/keyrings/subtle-archive-keyring.gpg), the signature must verify.
# - On a machine without it, the key comes from the bundle's subtle-archive-keyring package, and its fingerprint
#   must match the one in the release record: give it with --fingerprint, or confirm it when asked.
# - --allow-unsigned installs an unsigned bundle, for test builds only, and only on a machine without Subtle's key.
#
# Without --cpu or --cuda it installs the CUDA build only on a machine with a working NVIDIA GPU and TPM 2.0,
# because GPU use requires TPM 2.0; any other machine gets the CPU build.
set -eu
cd "$(dirname "$0")"

die() { echo "install.sh: $*" >&2; exit 1; }
[ "$(id -u)" = 0 ] || die "run as root (sudo ./install.sh)"

variant=auto fingerprint='' allow_unsigned=no
while [ $# -gt 0 ]; do
    case $1 in
    --cpu) variant=cpu ;;
    --cuda) variant=cuda ;;
    --fingerprint) fingerprint=$(echo "${2:-}" | tr -d ' ' | tr a-f A-F); shift ;;
    --allow-unsigned) allow_unsigned=yes ;;
    *) die "usage: sudo ./install.sh [--cpu|--cuda] [--fingerprint FINGERPRINT] [--allow-unsigned]" ;;
    esac
    shift
done

keyring=/usr/share/keyrings/subtle-archive-keyring.gpg
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# Print the fingerprint of the primary key that made a valid signature of SHA256SUMS, using KEYRING.
signer() {
    gpgv --status-fd 1 --keyring "$1" SHA256SUMS.asc SHA256SUMS 2>/dev/null |
        awk '$2 == "VALIDSIG" { print ($12 != "" ? $12 : $3) }'
}

echo "Checking the bundle"
if [ -f SHA256SUMS.asc ]; then
    if [ -f "$keyring" ]; then
        fpr=$(signer "$keyring")
        [ -n "$fpr" ] || die "SHA256SUMS is not signed by a key in $keyring; do not install this bundle"
        echo "Signed by Subtle's release key $fpr"
    else
        set -- debs/subtle-archive-keyring_*.deb
        [ -f "$1" ] || die "no Subtle keyring is installed and the bundle has none"
        dpkg-deb --fsys-tarfile "$1" | tar -xO ./usr/share/keyrings/subtle-archive-keyring.gpg > "$tmp/keyring.gpg"
        fpr=$(signer "$tmp/keyring.gpg")
        [ -n "$fpr" ] || die "SHA256SUMS is not signed by the key in the bundle's keyring package"
        if [ -z "$fingerprint" ]; then
            echo "This machine does not have Subtle's release key yet. The bundle is signed by:"
            echo "    $fpr"
            printf "Does this match the release key fingerprint in the release record? Type yes to continue: "
            read -r answer < /dev/tty || answer=
            [ "$answer" = yes ] || die "fingerprint not confirmed"
        elif [ "$fingerprint" != "$fpr" ]; then
            die "the bundle is signed by $fpr, not by the expected $fingerprint"
        fi
    fi
elif [ "$allow_unsigned" = yes ] && [ ! -f "$keyring" ]; then
    echo "warning: installing an unsigned bundle; use this for test builds only" >&2
elif [ -f "$keyring" ]; then
    die "the bundle is not signed (no SHA256SUMS.asc), and a machine with Subtle's key installs only signed bundles"
else
    die "the bundle is not signed (no SHA256SUMS.asc); pass --allow-unsigned only for a test build"
fi
sha256sum -c --quiet SHA256SUMS || die "a file does not match SHA256SUMS; do not install this bundle"
for f in debs/*.deb; do
    grep -q " $f\$" SHA256SUMS || die "$f is not listed in SHA256SUMS"
done

has_tpm2() {
    [ "$(cat /sys/class/tpm/tpm0/tpm_version_major 2>/dev/null)" = 2 ] || [ -e /dev/tpmrm0 ]
}

case $variant in
cuda) has_tpm2 || die "the CUDA build requires TPM 2.0, and none was found" ;;
auto) if nvidia-smi -L >/dev/null 2>&1 && has_tpm2; then variant=cuda; else variant=cpu; fi ;;
esac

if [ "$variant" = cuda ]; then service=$(ls debs/subtle-native-cuda_*.deb); else service=$(ls debs/subtle-native_*.deb); fi
echo "Installing the $variant build: $service"
# shellcheck disable=SC2046
apt-get install -y "./$service" \
    $(ls debs/subtle-archive-keyring_*.deb debs/subtle-native-model-*.deb 2>/dev/null | sed 's|^|./|')

echo "Checking the hardware"
if [ "$variant" = cuda ]; then
    subtle-native site-check --hardware-only || true
else
    subtle-native site-check --hardware-only --no-gpu || true
fi
echo "Next: write /etc/subtle/native/config.toml from /opt/subtle/native/share/config.example.toml, run 'subtle-native site-check', then 'systemctl start subtle-native'."
