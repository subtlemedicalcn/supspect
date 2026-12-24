#!/bin/sh
# Build subtle-archive-keyring, which installs Subtle's release public key as
# /usr/share/keyrings/subtle-archive-keyring.gpg, where install.sh looks for it.
# Usage: packaging/build-keyring-deb.sh PUBLIC_KEY VERSION OUTDIR
#   PUBLIC_KEY: the release key's public part, armored or binary, as exported by gpg --export.
set -eu
umask 022

key=$1 version=$2 out=$3
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
chmod 0755 "$stage"

install -d "$stage/usr/share/keyrings"
if grep -q "BEGIN PGP PUBLIC KEY BLOCK" "$key"; then
    gpg --batch --dearmor < "$key" > "$stage/usr/share/keyrings/subtle-archive-keyring.gpg"
else
    cp "$key" "$stage/usr/share/keyrings/subtle-archive-keyring.gpg"
fi
chmod 0644 "$stage/usr/share/keyrings/subtle-archive-keyring.gpg"

mkdir -p "$out"
fpm -s dir -t deb -C "$stage" -p "$out" \
    -n subtle-archive-keyring -v "$version" --architecture all \
    --maintainer "Subtle Medical" --vendor "Subtle Medical" --license proprietary \
    --description "Subtle Medical release signing key, which verifies Subtle Native Core bundles" \
    --deb-no-default-config-files --deb-compression xz \
    usr
