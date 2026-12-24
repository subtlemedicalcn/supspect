#!/bin/sh
# Build a model package: subtle-native-model-<product>, installing MODEL_FILE as
# /opt/subtle/native/models/<product>/model.pth.
# Usage: packaging/build-model-deb.sh PRODUCT MODEL_VERSION MODEL_FILE OUTDIR
# The model is not encrypted yet; model encryption comes with the key store.
set -eu
umask 022

product=$1 version=$2 model=$3 out=$4
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
chmod 0755 "$stage"

dir=$stage/opt/subtle/native/models/$product
install -D -m 0644 "$model" "$dir/model.pth"
sha256sum "$model" | sed "s|  .*|  model.pth|" > "$dir/SHA256SUMS"

mkdir -p "$out"
fpm -s dir -t deb -C "$stage" -p "$out" \
    -n "subtle-native-model-$product" -v "$version" --architecture all \
    --depends subtle-native \
    --maintainer "Subtle Medical" --vendor "Subtle Medical" --license proprietary \
    --description "Subtle Native Core: $product model $version" \
    --after-install "$(dirname "$0")/model-postinst" \
    --deb-no-default-config-files --deb-compression zst \
    opt
