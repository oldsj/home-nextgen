# A bench for radios

Mosquitto 2.0.23 and Z-Wave JS UI 11.28.1, the real programs, with made-up devices. They run in Docker on a network that leads nowhere. The devices hang on the pretend stick that Z-Wave JS brings for its own developers: two dimmers, a plug, a leak sensor, a light that nobody chose, and a lock with codes. The lock stands for what must never be reached, on whichever radio it is.

```
experiments/radios/bench.sh check     # about 40 seconds, ends with YES or NO, removes everything
experiments/radios/bench.sh serve     # leaves it running, with the broker on 127.0.0.1:18883
experiments/radios/bench.sh           # the rest: watch, tell, send, down
```

`serve` is for our own service. It connects as `house`, and the password is in `target/radio-bench/house-password`. It needs a second network for that, because Docker publishes no port of an `--internal` one. Only the broker is in it, its port is on this computer only, and nothing can go out that way either.

Passwords and keys are made at each start.

## Before you move or reinstall Z-Wave JS UI

**Take its whole store folder along, or it deletes every code on the lock.** Without the files that it keeps there about the network (`*.jsonl`), it takes each device for a new one, and it clears the codes of a new lock without asking. Bringing only `settings.json` isn't enough: with the settings there and those files gone, the pretend lock lost its code. The same goes for a store folder that was lost or didn't get mounted. A restart with the folder in place leaves the codes alone.

So before a move, stop it, copy the folder, and start it in the new place only when the copy is there.

## Who may do what

**Turning on MQTT in Z-Wave JS UI opens the lock to everybody who may write to the broker.** Besides the devices, it listens to `zwave/_CLIENTS/.../api/#` and `multicast/#`. Whoever writes there can unlock the door, read out and change its codes, add devices, and run any JavaScript. Its settings can't turn that off, not even with only chosen values ("configured manually").

What closes it is the broker's access list, [access.acl](access.acl):

1. **The gateway gets an account of its own that may read only the orders for chosen lights and plugs.** Then no other order ever arrives there, whoever sends it.
2. The same account may write only what the chosen devices say. By itself the gateway also tells about the others, such as when each was last heard.
3. `house` may write only those same orders.
4. Full topics, no `#` or `+` in a line for orders.

Once a broker has an access list, everybody who isn't in it gets nothing. So all others that use the broker need their lines first.

## What `check` proves

With the list, 20 messages, each sent by `house` over both versions of MQTT and by somebody who may do everything on the broker, plus a last will:

- The lock gets no order, and its codes stay.
- A light of the same model as a chosen one, but not chosen itself, stays off. The settings can't make that difference, because they go by model. The list can.
- Nothing about either comes out, and `house` gets only its own topics.
- Somebody who takes the gateway's client ID throws it out for some seconds, and gets nothing.
- The chosen lights and the plug work, and a light where nothing happens still gives a new time.
- Zigbee2MQTT's account hears only the order for its chosen light.

Then without the list: five ways and a last will do unlock it, and the rest of the harm happens too. So the first part would notice.

## Zigbee2MQTT

It needs a real stick, so this is from its source (2.14.4). Only its account on the broker was tried, with a stand-in.

- `zigbee2mqtt/bridge/request/...` lets devices in, renames them, changes the settings, and can store and run JavaScript. That last part is off in new installs (`advanced.enable_external_js`), but on in old ones whose settings don't mention it.
- Give only the full topics `zigbee2mqtt/urchin-lamp/set`, and `/get` to ask how it is. Never one with `#` or `+`.
- With its account as in the list, new devices can be let in only on its own page. That page doesn't go over the broker, so no list guards it. It needs a password (`frontend.auth_token`), and has none unless somebody sets it.
- An order for a chosen light can hold any Zigbee command for that light, even a factory reset, but for no other device. A group is all of its members.

## Good to know

- **A name is all that tells devices apart.** A chosen light with a new name isn't heard any more. It still obeys its old name until Z-Wave JS UI restarts. If another light gets a chosen name, that light obeys. The lock didn't, even with a chosen name, because no value of it is in the settings.
- An order that the broker refuses looks like one that worked, unless the sender speaks MQTT 5.
- A kept (retained) order is carried out again at every start of the gateway. An empty message turns a light off.
- `disableOptimisticValueUpdate` has to be on. Without it the gateway reports what it ordered as if the light had said so.
- After a restart the gateway sends what it remembers as if it were new. Only the old `time` in it tells.

## Not tried

A real stick or radio, Zigbee2MQTT itself, `sendEvents`, a fade time in an order, a broker with TLS, and battery devices that sleep. The polls every 10 seconds are for the bench: a real network needs minutes.
