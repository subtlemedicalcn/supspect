#!/bin/sh
# Build a subtle-native .deb from a release binary.
# Usage: packaging/build-deb.sh cpu|cuda BINARY VERSION OUTDIR [CUDA_LIB_DIR]
#   cpu:  package subtle-native, for machines without a GPU, on Ubuntu 20.04 and later.
#   cuda: package subtle-native-cuda, which bundles the CUDA libraries from CUDA_LIB_DIR in
#         /opt/subtle/native/lib; the binary finds them through its $ORIGIN/../lib runpath.
set -eu
umask 022

variant=$1 bin=$2 version=$3 out=$4 cuda_lib=${5:-/usr/local/cuda-12.8/lib64}
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
# A test build trusts a license root key whose private half is in this repository.
if grep -q 'TEST BUILD: accepts licenses' "$bin"; then
    echo "build-deb: $bin is a test-keys build and must not be packaged" >&2
    exit 1
fi
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
chmod 0755 "$stage"

opt=$stage/opt/subtle/native
install -D -m 0755 "$bin" "$opt/bin/subtle-native"
install -D -m 0644 "$root/config/config.example.toml" "$opt/share/config.example.toml"
install -D -m 0644 "$root/docs/sre.org" "$opt/share/doc/sre.org"
install -D -m 0644 "$root/docs/users.org" "$opt/share/doc/users.org"
install -D -m 0644 "$here/subtle-native.service" "$stage/usr/lib/systemd/system/subtle-native.service"
install -d "$stage/usr/bin"
ln -s /opt/subtle/native/bin/subtle-native "$stage/usr/bin/subtle-native"
# The data lives in /var/lib/subtle/native; the link is for people used to one tree.
ln -s /var/lib/subtle/native "$opt/data"

case $variant in
cpu)
    name=subtle-native other=subtle-native-cuda
    # Ubuntu 20.04's dpkg cannot unpack zstd.
    compression=xz
    set -- --depends libc6 --depends libgcc-s1
    ;;
cuda)
    name=subtle-native-cuda other=subtle-native
    # Ubuntu 24.04 only; zstd packs the CUDA libraries far faster than xz.
    compression=zst
    for lib in libcublas.so.12 libcublasLt.so.12 libcurand.so.10 libcudart.so.12; do
        # Copy the real file under the soname the binary asks for.
        install -D -m 0644 "$(readlink -f "$cuda_lib/$lib")" "$opt/lib/$lib"
    done
    readelf -d "$bin" | grep -q 'RUNPATH.*\$ORIGIN/../lib' ||
        { echo "build-deb: $bin lacks the \$ORIGIN/../lib runpath; build it with make build-cuda" >&2; exit 1; }
    set -- --depends libc6 --depends libgcc-s1 --depends libstdc++6 --provides subtle-native
    ;;
*)
    echo "usage: $0 cpu|cuda BINARY VERSION OUTDIR [CUDA_LIB_DIR]" >&2
    exit 2
    ;;
esac

mkdir -p "$out"
fpm -s dir -t deb -C "$stage" -p "$out" \
    -n "$name" -v "$version" --architecture amd64 \
    --conflicts "$other" --replaces "$other" "$@" \
    --maintainer "Subtle Medical" --vendor "Subtle Medical" --license proprietary \
    --description "Subtle Native Core: DICOM image enhancement service ($variant build)" \
    --after-install "$here/postinst" --before-remove "$here/prerm" --after-remove "$here/postrm" \
    --deb-no-default-config-files --deb-compression "$compression" \
    opt usr
