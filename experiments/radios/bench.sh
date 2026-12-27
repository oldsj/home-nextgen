#!/usr/bin/env bash
# Real programs, made-up devices: Mosquitto and Z-Wave JS UI in Docker, on a network that leads nowhere.
#
#   bench.sh check               proves what the README says, removes everything, and ends with YES or NO
#   bench.sh serve [PORT]        starts it and leaves it running, with the broker on 127.0.0.1:18883
#   bench.sh watch               everything that goes over the broker, as it comes
#   bench.sh tell ['{"node": 2, "wall": 40}']       plays the world (see stick.cjs), says how the devices are
#   bench.sh send USER TOPIC MESSAGE [retain]       says something as `house`, `other` or `gateway`
#   bench.sh down                removes all of it
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
broker=eclipse-mosquitto@sha256:6a332cc7a8dbe011cbc076180cbb76b37c6f0f55809682ea08e7980ef0112ad9 # 2.0.23, 2026-11-17
zwave=zwavejs/zwave-js-ui@sha256:3cb6d586b87213e376a91705ad0ad1bbf22e30189e2e26c63e3aadfce79b2f5e # 11.28.1, 2026-12-19
name=radio-bench
app=/usr/src/app # Z-Wave JS UI's folder in its image. The checks and the pretend stick use what it brings.
secret=$here/../../target/radio-bench/house-password

run_in() { docker run --label "$name=$here" --volume "$name:/bench" --network "$@"; }
run() { run_in "$name" "$@"; }
broker_in() { run_in "$@" -d --name "$name-broker" --cpus 0.5 --memory 128m "$broker" mosquitto -c /bench/mosquitto.conf >/dev/null; }
node_in() { run --cpus 0.5 --memory 256m --workdir "$app" --volume "$name:$app/bench:ro" "$@"; }
tool() { node_in --rm "$zwave" node bench/check.mjs "$@"; }

down() {
  docker ps -aq --filter "label=$name=$here" | xargs docker rm -f >/dev/null 2>&1 || true
  docker network rm "$name" "$name-port" >/dev/null 2>&1 || true
  docker volume rm "$name" >/dev/null 2>&1 || true
  rm -f "$secret"
  rmdir "$(dirname "$secret")" 2>/dev/null || true
}

# Passwords and keys are new each time.
# shellcheck disable=SC2016 # it runs in the container
fill='
cd /bench; tar x; mkdir store passwords; cp nodes.json store/; cp access.acl access.now
random() { head -c 16 /dev/urandom | od -An -tx1 | tr -d " \n"; }
touch hashed; chmod 600 hashed
for user in gateway zigbee house other watcher; do
  random >passwords/$user
  mosquitto_passwd -b hashed $user "$(cat passwords/$user)"
done
sed -e "s/PASSWORD/$(cat passwords/gateway)/" -e "s/KEY_1/$(random)/" -e "s/KEY_2/$(random)/" \
  -e "s/KEY_3/$(random)/" -e "s/KEY_4/$(random)/" settings.json >store/settings.json
chown mosquitto hashed access.now; chmod 600 access.now'

up() {
  if docker ps -q --filter "label=$name" | xargs docker inspect --format "{{index .Config.Labels \"$name\"}}" 2>/dev/null | grep -vxF "$here"; then
    echo "That folder has a bench running. One at a time: stop it there with \`bench.sh down\`." >&2
    exit 1
  fi
  down
  docker network create --internal "$name" >/dev/null
  docker volume create "$name" >/dev/null
  tar c --no-xattrs -C "$here" . | docker run --rm -i --network none --volume "$name:/bench" "$broker" sh -euc "$fill"
  if [ -z "${1:-}" ]; then
    broker_in "$name" --network-alias broker
  else
    # Docker publishes no port of an --internal network. So the broker, and nothing else, is also in a
    # second one, where its port is on this computer only. That one has no way out either: without
    # masquerade, no answer from outside finds its way back.
    docker network create --opt com.docker.network.bridge.enable_ip_masquerade=false "$name-port" >/dev/null
    broker_in "$name-port" --publish "127.0.0.1:$1:1883"
    docker network connect --alias broker "$name" "$name-broker"
  fi
  node_in -d --name "$name-stick" --network-alias stick "$zwave" node node_modules/zwave-js/bin/mock-server.cjs -c "$app/bench/stick.cjs" >/dev/null
  run -d --name "$name-gateway" --cpus 2 --memory 1g --env STORE_DIR=/bench/store "$zwave" >/dev/null
}

case ${1:-} in
  check)
    trap down EXIT
    up
    good=yes
    echo "With the access list:"
    tool closed || good=no
    echo "Without it, somebody else on the broker:"
    docker exec "$name-broker" sh -c 'cat /bench/access-open.acl >/bench/access.now'
    docker kill --signal HUP "$name-broker" >/dev/null
    tool open || good=no
    if [ "$good" = no ]; then echo "NO: see the lines with WRONG."; exit 1; fi
    echo "YES: all of it is as the README says."
    ;;
  serve)
    port=${2:-18883}
    up "$port"
    tool ready
    mkdir -p "$(dirname "$secret")"
    (umask 077 && docker exec "$name-broker" cat /bench/passwords/house >"$secret")
    echo "The broker is on 127.0.0.1:$port, for \`house\` with the password in"
    echo "  $(cd "$(dirname "$secret")" && pwd)/house-password"
    echo "What \`house\` may use is in access.acl. \`bench.sh down\` ends it."
    ;;
  watch) tool watch ;;
  tell | send) tool "$@" ;;
  down) down ;;
  *) sed -n '2,/^set/p' "$0" | sed -e '$d' -e 's/^# \{0,1\}//'; exit 2 ;;
esac
