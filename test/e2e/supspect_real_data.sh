#!/usr/bin/env bash
# End-to-end check of subtle-native with SupSPECT on real data, on one machine:
# DCMTK storescu plays the scanner and storescp plays PACS.
# Usage: test/e2e/supspect_real_data.sh <model.pth> <input.dcm> <work-dir> [dose] [binary]
# DEVICE=auto|cuda|cpu picks where SupSPECT runs (default auto).
set -euo pipefail
model=$(realpath "$1"); input=$(realpath "$2"); work=$3; dose=${4:-1/2}
bin=${5:-target/release/subtle-native}
port=${PORT:-11112}; pacs_port=${PACS_PORT:-11113}

mkdir -p "$work/pacs" "$work/data"
cat > "$work/config.toml" <<TOML
[node]
ae_title = "SUBTLE"
bind = "127.0.0.1"
port = $port
data_dir = "$work/data"
series_quiet_seconds = 2
[[destinations]]
name = "pacs"
ae_title = "PACS"
host = "127.0.0.1"
port = $pacs_port
[products.supspect]
model = "$model"
dose = "$dose"
device = "${DEVICE:-cpu}"
TOML

storescp -aet PACS -od "$work/pacs" "$pacs_port" & pacs=$!
"$bin" --config "$work/config.toml" > "$work/native.log" 2>&1 & core=$!
trap 'kill $core $pacs 2>/dev/null || true' EXIT

for _ in $(seq 60); do grep -q "listening on" "$work/native.log" && break; sleep 1; done
grep -q "listening on" "$work/native.log" || { cat "$work/native.log"; exit 1; }
echoscu -aec SUBTLE 127.0.0.1 "$port"
start=$(date +%s.%N)
storescu -xs -aet SCANNER -aec SUBTLE 127.0.0.1 "$port" "$input"
for _ in $(seq 120); do [ -n "$(ls -A "$work/pacs")" ] && break; sleep 0.5; done
end=$(date +%s.%N)
[ -n "$(ls -A "$work/pacs")" ] || { echo "PACS received nothing"; cat "$work/native.log"; exit 1; }
sleep 1
echo "PACS received: $(ls "$work/pacs")"
echo "scanner send to PACS receipt: $(echo "$end - $start" | bc) s (includes the 2 s quiet period)"
echo "--- service log"; cat "$work/native.log"
