#!/bin/sh
# Make the offline bundle subtle-native_<VERSION>.tar from the packages in DEBDIR:
# subtle-native*, and subtle-archive-keyring, which carries the release key's public part.
# Usage: packaging/bundle.sh VERSION DEBDIR OUTDIR
# With GPG_KEY set, SHA256SUMS is signed with that key as SHA256SUMS.asc; install.sh refuses an unsigned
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
    gpg --batch --yes --local-user "$GPG_KEY" --armor --detach-sign -o "$stage/$name/SHA256SUMS.asc" "$stage/$name/SHA256SUMS"
else
    echo "bundle: GPG_KEY is not set, so the bundle is unsigned and only for tests" >&2
fi
mkdir -p "$out"
tar -C "$stage" -cf "$out/$name.tar" "$name"
echo "$out/$name.tar"
