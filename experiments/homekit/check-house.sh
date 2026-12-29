#!/usr/bin/env bash
# Checks the whole service through HomeKit, with the made-up house and a controller that isn't ours.
# It listens on this machine only, announces nothing, and takes about ten seconds after the build.
#
#   experiments/homekit/check-house.sh [PORT]
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
port=${1:-7128}
tmp=$(mktemp -d)
service=
cleanup() { [ -z "$service" ] || kill "$service" 2>/dev/null || true; rm -rf "$tmp"; }
trap cleanup EXIT

cd "$here/../.."
cargo build -q --locked -p house
# The example, but Apple Home may unlock too, and everything it writes is in a folder that goes away.
sed -e "s|127.0.0.1:7117|127.0.0.1:$((port + 1))|" -e "s|127.0.0.1:7118|127.0.0.1:$port|" -e "s|\"data/|\"$tmp/|" \
  -e '/^name = "homekit"$/,/^\[\[callers\]\]$/s|^may = \["read", "control", "lock"\]|may = ["read", "control", "lock", "unlock"]|' \
  examples/tide-cottage.toml >"$tmp/house.toml"
key=$(target/debug/house new-key | tee "$tmp/key" | sed -n 's/^key, .*: //p')
printf '\n[[callers]]\nname = "captain"\ndevices = "all"\nmay = ["read", "control", "lock", "unlock", "pretend"]\nkey_hash = "%s"\n' \
  "$(sed -n 's/^key_hash.*: //p' "$tmp/key")" >>"$tmp/house.toml"
target/debug/house new-bridge "$tmp/house.toml" >/dev/null
target/debug/house run "$tmp/house.toml" 2>"$tmp/log" &
service=$!
for _ in $(seq 50); do grep -q 'homekit: listening' "$tmp/log" && break; sleep 0.1; done
sleep 1 # the pretend devices connect
# Pretend devices fail now and then, on purpose. Not here.
for device in jellyfish-lamp barnacle-bolt; do
  curl -fsS -H "Authorization: Bearer $key" -d '{"fails_percent": 0}' "http://127.0.0.1:$((port + 1))/pretend/$device"
done
uv run -q --script "$here/check.py" --port "$port" --code "$(cat "$tmp/setup-code")" || { cat "$tmp/log" >&2; exit 1; }
