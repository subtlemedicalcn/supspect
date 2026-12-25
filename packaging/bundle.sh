#!/bin/sh
# Make the offline bundle subtle-native_<VERSION>.tar from the packages in DEBDIR:
# subtle-native*, and subtle-archive-keyring, which carries the release key's public part.
# Usage: packaging/bundle.sh VERSION DEBDIR OUTDIR
# With GPG_KEY set, SHA256SUMS is signed with that key as SHA256SUMS.asc, reading the key's passphrase from
# GPG_PASSPHRASE_FILE when that is set; install.sh refuses an unsigned
# bundle unless given --allow-unsigned, which is for test builds only.
set -eu

version=$1 debs=$2 out=$3
here=$(cd "$(dirname "$0")" && pwd)
name=subtle-native_$version
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

mkdir -p "$stage/$name/debs"
cp "$debs"/subtle-native*.deb "$stage/$name/debs/"
cp "$debs"/subtle-archive-keyring_*.deb "$stage/$name/debs/" 2>/dev/null ||
    echo "bundle: no subtle-archive-keyring package in $debs; machines without Subtle's key cannot verify the bundle" >&2
install -m 0755 "$here/install.sh" "$stage/$name/install.sh"
(cd "$stage/$name" && sha256sum install.sh debs/*.deb > SHA256SUMS)
if [ -n "${GPG_KEY:-}" ]; then
    # With GPG_PASSPHRASE_FILE set, gpg reads the key's passphrase from that file instead of asking for it.
    set -- --batch --yes --local-user "$GPG_KEY"
    if [ -n "${GPG_PASSPHRASE_FILE:-}" ]; then
        [ -r "$GPG_PASSPHRASE_FILE" ] || { echo "bundle: cannot read GPG_PASSPHRASE_FILE $GPG_PASSPHRASE_FILE" >&2; exit 1; }
        set -- "$@" --pinentry-mode loopback --passphrase-file "$GPG_PASSPHRASE_FILE"
    fi
    gpg "$@" --armor --detach-sign -o "$stage/$name/SHA256SUMS.asc" "$stage/$name/SHA256SUMS"
else
    echo "bundle: GPG_KEY is not set, so the bundle is unsigned and only for tests" >&2
fi
mkdir -p "$out"
tar -C "$stage" -cf "$out/$name.tar" "$name"
echo "$out/$name.tar"
