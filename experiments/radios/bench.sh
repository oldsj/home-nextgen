#!/usr/bin/env bash
# Real programs, made-up devices: Mosquitto, Z-Wave JS UI and Zigbee2MQTT in Docker, on a network that leads
# nowhere.
#
#   bench.sh check               proves what the README says, removes everything, and ends with YES or NO
#   bench.sh house               our own service against Zigbee2MQTT, about six minutes, YES or NO
#   bench.sh lights              our own service and `zwave-lights` against Z-Wave JS UI, about three minutes, YES or NO
#   bench.sh serve [PORT]        starts it and leaves it running, with the broker on 127.0.0.1:18883
#   bench.sh watch               everything that goes over the broker, as it comes
#   bench.sh tell ['{"node": 2, "wall": 40}']       plays the world (see README.md), says how the devices are
#   bench.sh please VERB WHO     what Docker can do to one of them, such as `pause gateway`
#   bench.sh send USER TOPIC MESSAGE [retain]       says something as `house`, `other` or `gateway`
#   bench.sh down                removes all of it
#
# With ZWAVE_JS_UI=zwavejs/zwave-js-ui:VERSION it uses another version of that.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
broker=eclipse-mosquitto@sha256:6a332cc7a8dbe011cbc076180cbb76b37c6f0f55809682ea08e7980ef0112ad9 # 2.0.23, 2026-11-17
zwave=${ZWAVE_JS_UI:-zwavejs/zwave-js-ui@sha256:3cb6d586b87213e376a91705ad0ad1bbf22e30189e2e26c63e3aadfce79b2f5e} # 11.28.1, 2026-12-19
zigbee=koenkk/zigbee2mqtt@sha256:c8148d9f81561af71078b4d74515911748366c32ca6e8a722923b6d2e53ec76a # 2.14.4, 2026-12-01
name=radio-bench
broker_ip=192.0.2.20 # it stays the same when the broker starts again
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
  docker image rm "$name-house" "$name-lights" >/dev/null 2>&1 || true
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
sed -i -e "s/PASSWORD/$(cat passwords/zigbee)/" \
  -e "s/NETWORK_KEY/$(head -c 16 /dev/urandom | od -An -v -tu1 | xargs | tr " " ,)/" zigbee/configuration.yaml
chown mosquitto hashed access.now; chmod 600 access.now'

up() {
  if docker ps -q --filter "label=$name" | xargs docker inspect --format "{{index .Config.Labels \"$name\"}}" 2>/dev/null | grep -vxF "$here"; then
    echo "That folder has a bench running. One at a time: stop it there with \`bench.sh down\`." >&2
    exit 1
  fi
  down
  docker network create --internal --subnet 192.0.2.0/24 "$name" >/dev/null
  docker volume create "$name" >/dev/null
  # Without the first word, a Mac adds files of its own, and Zigbee2MQTT takes one for a converter.
  COPYFILE_DISABLE=1 tar c --no-xattrs -C "$here" . | docker run --rm -i --network none --volume "$name:/bench" "$broker" sh -euc "$fill"
  if [ -z "${1:-}" ]; then
    broker_in "$name" --network-alias broker --ip "$broker_ip"
  else
    # Docker publishes no port of an --internal network. So the broker, and nothing else, is also in a
    # second one, where its port is on this computer only. That one has no way out either: without
    # masquerade, no answer from outside finds its way back.
    docker network create --opt com.docker.network.bridge.enable_ip_masquerade=false "$name-port" >/dev/null
    broker_in "$name-port" --publish "127.0.0.1:$1:1883"
    docker network connect --alias broker --ip "$broker_ip" "$name" "$name-broker"
  fi
  node_in -d --name "$name-stick" --network-alias stick "$zwave" node node_modules/zwave-js/bin/mock-server.cjs -c "$app/bench/stick.cjs" >/dev/null
  # Like a pod: it does nothing but hold the network that the gateway and `zwave-lights` share, also while one of
  # them is gone.
  run -d --name "$name-pod" --network-alias gateway --memory 16m "$broker" tail -f /dev/null >/dev/null
  run_in "container:$name-pod" -d --name "$name-gateway" --cpus 2 --memory 1g --env STORE_DIR=/bench/store "$zwave" >/dev/null
  node_in -d --name "$name-zigbee-stick" --network-alias zigbee-stick "$zwave" node bench/zigbee-stick.cjs >/dev/null
  run -d --name "$name-zigbee" --cpus 1 --memory 512m --env ZIGBEE2MQTT_DATA=/bench/zigbee "$zigbee" >/dev/null
}

# Builds one of our programs and puts it where the checks find it.
build() {
  docker build -q -t "$name-$1" --target "$2" "$here/../.." >/dev/null
  docker create --label "$name=$here" --name "$name-$1-files" "$name-$1" >/dev/null
  docker cp -q "$name-$1-files:/$2" - | docker run --rm -i --network none --volume "$name:/bench" "$broker" tar x -C /bench
}

# What a check asks for goes to Docker, the rest to the screen.
play() {
  node_in --rm "$@" | while IFS= read -r line; do
    case $line in
      "please "*) read -r _ verb which <<<"$line" && docker "$verb" "$name-$which" >/dev/null ;;
      *) printf '%s\n' "$line" ;;
    esac
  done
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
  house)
    trap down EXIT
    up
    build house house
    play "$zwave" node bench/house.mjs || { echo "NO: see the lines with WRONG."; exit 1; }
    echo "YES: all of it is as the README says."
    ;;
  lights)
    trap down EXIT
    up
    build house house
    build lights zwave-lights
    docker create --label "$name=$here" --name "$name-lights" --network "container:$name-pod" --volume "$name:/bench:ro" \
      --memory 32m --cpus 0.5 --read-only --cap-drop ALL "$name-lights" run /bench/lights-files/zwave-lights.toml >/dev/null
    good=yes
    play --ip 192.0.2.30 "$zwave" node bench/lights.mjs || good=no
    if docker logs "$name-lights" 2>&1 | grep -F 731942 >/dev/null; then echo "  WRONG  the lock's code is in the log"; good=no; fi
    if [ "$good" = no ]; then docker logs "$name-lights" 2>&1; echo "NO: see the lines with WRONG."; exit 1; fi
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
  please) docker "$2" "$name-$3" >/dev/null ;;
  down) down ;;
  *) sed -n '2,/^set/p' "$0" | sed -e '$d' -e 's/^# \{0,1\}//'; exit 2 ;;
esac
