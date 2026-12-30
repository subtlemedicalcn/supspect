#!/usr/bin/env bash
# End-to-end check of licensing: provision an appliance, issue, install, show, revoke, and refuse what is wrong.
# Usage: test/e2e/license.sh <dir with subtle-native and subtle-nativecore-license, built with test-keys>
set -euo pipefail
bin=$(realpath "$1"); here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
cd "$work"
export SUBTLE_LICENSE_HOME=$work/home SUBTLE_TEST_DISK_SERIAL=TEST-DISK-1
tool() { "$bin/subtle-nativecore-license" "$@"; }
native() { "$bin/subtle-native" "$@" 2>&1; }
# paths <appliance>: the options that put an appliance's files in its own folder.
paths() { echo "--license-file $work/$1/license.json --state-dir $work/$1"; }
refuse() { # refuse <expected message> <command...>
    local why=$1 out; shift
    if out=$("$@"); then echo "FAIL: accepted: $*"; exit 1; fi
    [[ $out == *"$why"* ]] || { echo "FAIL: expected '$why', got: $out"; exit 1; }
    echo "ok: refused, $why"
}
field() { python3 -I -c 'import json,sys; print(json.load(sys.stdin)[sys.argv[1]])' "$1"; }
day() { date -u -d "$1" +%F; }

tool issuing new --id issuing-a --root "$here/../fixtures/license-test-root.key" >/dev/null
tool issuing new --id issuing-b --root "$here/../fixtures/license-test-root.key" >/dev/null
python3 -I - <<'PY'
import json, struct
h = json.dumps({"w": {"dtype": "F32", "shape": [2], "data_offsets": [0, 8]}}).encode()
open("model.safetensors", "wb").write(struct.pack("<Q", len(h)) + h + bytes(8))
PY
tool model encrypt --product supspect --version 1.0.0 --in model.safetensors --out supspect.snm >/dev/null
issue() { tool issue --request "$1/request.json" --issuing-key "$2" --product supspect:1.0.0:cpu --expires "$(day '+300 days')" --out "$3"; }

mkdir a b
refuse "TPM key store is not implemented" native provision --site Hospital $(paths a)
native provision --key-store file --site "测试医院" --out a/request.json $(paths a)
native provision --key-store file --site "测试医院" --out a/again.json $(paths a) >/dev/null
cmp a/request.json a/again.json && echo "ok: provisioning again keeps the key"
native provision --key-store file --site Other --out b/request.json $(paths b) >/dev/null

refuse "no license is installed" native license show $(paths a)
old=$(issue a issuing-a old.json | field license_id)
sleep 1
new=$(issue a issuing-a new.json | field license_id)
native license install new.json $(paths a)
native license show $(paths a)
refuse "already accepted one" native license install old.json $(paths a)
refuse "for another appliance" native license install new.json $(paths b)
SUBTLE_TEST_DISK_SERIAL=TEST-DISK-2 refuse "another machine" native license show $(paths a)

tool revoke --first --issuing-key issuing-a --license "$old" --out r1.json >/dev/null
tool revoke --previous r1.json --issuing-key issuing-b --license "$new" --revoke-issuing-key issuing-a --out r2.json >/dev/null
native license install r1.json $(paths a)
native license show $(paths a) >/dev/null && echo "ok: a list naming another license changes nothing"
native license install r2.json $(paths a)
refuse "revokes its issuing key issuing-a" native license show $(paths a)
refuse "not newer" native license install r1.json $(paths a)
sleep 1
issue a issuing-b reissued.json >/dev/null
native license install reissued.json $(paths a)
native license show $(paths a) >/dev/null && echo "ok: a license from another issuing key works again"
echo "licensing end to end: PASS"
