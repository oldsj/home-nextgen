#!/usr/bin/env bash
# Memory, idle CPU and start time of one HomeKit option, on Linux ARM64 in Docker.
#
#   experiments/homekit/measure.sh node                               the Node helper (npm ci first)
#   experiments/homekit/measure.sh rust [FOLDER] [PACKAGE] [EXAMPLE]  a Rust example, called with: PORT STATE_FOLDER
#   experiments/homekit/measure.sh house                              the whole service, with the made-up house
#
# FOLDER is a cargo workspace, this repo unless given; it is copied, never changed. PACKAGE is homekit and EXAMPLE
# is pretend unless given. Measuring takes about a minute, after the first run has fetched images and built. The
# server has a network of its own with only a loopback interface, so nothing can leave it. It gets 1 GB of memory
# like the board, and the controllers are check.py's, in another container. The containers are removed at the
# end; the images and the two volumes for cargo stay.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
port=51826 code=101-48-005 controllers=8 idle_seconds=10 starts=5
node_image=node:24-trixie-slim rust_image=rust:1.100.1-slim-trixie run_image=debian:trixie-slim check_image=homekit-check
option=${1:-}
server=homekit-measure-$$ client=homekit-measure-client-$$

cleanup() { docker rm -f "$server" "$client" >/dev/null 2>&1 || true; }
trap cleanup EXIT
in_server() { docker exec "$server" "$@"; }

docker build -q -t "$check_image" - >/dev/null <<'DOCKERFILE'
FROM python:3.14-slim-trixie
RUN pip install --no-cache-dir --uploaded-prior-to P7D aiohomekit==4.0.1 cryptography==51.0.1
DOCKERFILE

case $option in
  node)
    [ -d "$here/node-helper/node_modules" ] || { echo "run npm ci in node-helper first" >&2; exit 2; }
    docker run -d --init --name "$server" --network none --memory 1g "$node_image" sleep 600 >/dev/null
    docker cp -q "$here/node-helper" "$server:/app"
    docker exec -d "$server" node /app/pretend-service.ts /tmp/s "$port"
    program='env ANNOUNCE=1 node /app/helper.ts /tmp/s /tmp/state'
    ;;
  rust)
    folder=${2:-$here/../..} package=${3:-homekit} example=${4:-pretend}
    git -C "$folder" ls-files -co --exclude-standard | tar --no-xattrs -C "$folder" -cf - -T - |
      docker run -i --rm --name "$client" -v homekit-measure-cargo:/usr/local/cargo/registry \
        -v "homekit-measure-target:/target" -e CARGO_TARGET_DIR=/target -e CARGO_HOME=/usr/local/cargo "$rust_image" \
        sh -c "mkdir /src && tar -C /src -xf - && cd /src && rm -f rust-toolchain.toml &&
          nice -n 15 cargo build -j 4 --release -q -p $package --example $example >&2 &&
          cp /target/release/examples/$example /target/$package-$example"
    docker run -d --init --name "$server" --network none --memory 1g -v homekit-measure-target:/target:ro "$run_image" \
      sleep 600 >/dev/null
    in_server cp "/target/$package-$example" /server
    program="/server $port /tmp/state"
    ;;
  house)
    git -C "$here/../.." ls-files -co --exclude-standard | tar --no-xattrs -C "$here/../.." -cf - -T - |
      docker run -i --rm --name "$client" -v homekit-measure-cargo:/usr/local/cargo/registry \
        -v "homekit-measure-target:/target" -e CARGO_TARGET_DIR=/target -e CARGO_HOME=/usr/local/cargo "$rust_image" \
        sh -c "mkdir /src && tar -C /src -xf - && cd /src && rm -f rust-toolchain.toml &&
          nice -n 15 cargo build -j 4 --release -q -p house >&2"
    docker run -d --init --name "$server" --network none --memory 1g -v homekit-measure-target:/target:ro "$run_image" \
      sleep 600 >/dev/null
    in_server cp /target/release/house /server
    docker cp -q "$here/../../examples/tide-cottage.toml" "$server:/house.toml"
    in_server sh -c "sed -i -e 's|127.0.0.1:7118|127.0.0.1:$port|' -e 's|\"data/|\"/tmp/state/|' /house.toml &&
      /server new-bridge /house.toml >/dev/null && echo $code >/tmp/state/setup-code"
    program='/server run /house.toml'
    ;;
  *) sed -n '2,14p' "$0" >&2; exit 2 ;;
esac
in_server mkdir -p /tmp/state

# Starts the server and prints how many ms passed until it answered a request.
start() {
  in_server bash -c '
    begin=$(date +%s%N)
    setsid '"$program"' >/tmp/log 2>&1 & echo $! >/tmp/pid
    until exec 3<>/dev/tcp/127.0.0.1/'"$port"'; do
      kill -0 "$(cat /tmp/pid)" || { cat /tmp/log >&2; exit 1; }
      sleep 0.002
    done 2>/dev/null
    printf "GET /accessories HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n" >&3
    read -r _ <&3
    echo $((($(date +%s%N) - begin) / 1000000))'
}
stop() { in_server bash -c 'kill -9 "$(cat /tmp/pid)"; while kill -0 "$(cat /tmp/pid)" 2>/dev/null; do sleep 0.02; done'; }

times=()
for _ in $(seq "$starts"); do times+=("$(start)"); stop; done
start >/dev/null
echo "option: $option"
echo "start to first answer, ms: $(printf '%s\n' "${times[@]}" | sort -n | sed -n "$((starts / 2 + 1))p") (median of ${times[*]})"

# Memory now, and CPU over the next seconds, of the server process alone.
sample() {
  in_server bash -c '
    pid=$(cat /tmp/pid)
    ticks() { sed "s/.*) //" "/proc/$pid/stat" | { read -r -a f; echo $((f[11] + f[12])); }; }
    before=$(ticks); sleep '"$idle_seconds"'; after=$(ticks)
    awk -v name="$1" -v ms=$(((after - before) * 1000 / $(getconf CLK_TCK))) -v s='"$idle_seconds"' \
      "/^Rss:/ {rss=\$2} /^Pss:/ {pss=\$2} /^Private_/ {own+=\$2} END {
        printf \"%-22s RSS %6.1f MB   PSS %6.1f MB   private %6.1f MB   CPU %4d ms in %d s\n\",
          name, rss/1024, pss/1024, own/1024, ms, s}" "/proc/$pid/smaps_rollup"' _ "$1"
}
docker run -d --name "$client" --network "container:$server" "$check_image" sleep 600 >/dev/null
docker cp -q "$here/check.py" "$client:/check.py"
docker exec "$client" mkdir /marks
mark() { docker exec "$client" touch "/marks/$1"; }
await() {
  docker exec "$client" sh -c "for i in \$(seq 300); do
    [ -e /marks/$1 ] && exit 0; [ -e /marks/failed ] && break; sleep 0.1; done; cat /marks/log; exit 1"
}

sleep 2
sample "idle, not paired"
docker exec -d "$client" sh -c \
  "python /check.py --port $port --code $code --hold $controllers --marks /marks >/marks/log 2>&1"
await paired
sleep 2
sample "paired, 1 connected"
mark next
await held
sleep 2
sample "$controllers controllers"
in_server sh -c 'echo "threads: $(ls /proc/$(cat /tmp/pid)/task | wc -l)"'
mark "done"
