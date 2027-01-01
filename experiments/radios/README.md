# A bench for radios

Mosquitto 2.0.23, Z-Wave JS UI 11.28.1 and Zigbee2MQTT 2.14.4, the real programs, with made-up devices. They run in Docker on a network that leads nowhere.

- **Z-Wave:** the devices hang on the pretend stick that Z-Wave JS brings for its own developers: two dimmers, a plug, a leak sensor, a light that nobody chose, and a lock with codes. The lock stands for what must never be reached, on whichever radio it is.
- **Zigbee:** the stick is ours, [zigbee-stick.cjs](zigbee-stick.cjs), with a light, a plug that measures power, a leak sensor on a battery, and a plug that nobody chose. [More about it](#the-pretend-zigbee-stick).

```
experiments/radios/bench.sh check     # who may do what: about 40 seconds, ends with YES or NO, removes everything
experiments/radios/bench.sh house     # our own service against Zigbee2MQTT: about six minutes, the same way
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
- On Zigbee too, the chosen light works, the plug that nobody chose gets no order, and Zigbee2MQTT lets no device in and takes no JavaScript.

Then without the list: five ways and a last will do unlock it, and the rest of the harm happens too, on both radios. So the first part would notice.

## What `house` proves

Our own service, built from what is in this repo, with made-up settings, against the real Zigbee2MQTT:

- **Orders:** on and off are done when the plug says so. A plug that says yes, does nothing and goes on telling its volts is "not confirmed" and shown as it is. That needs `optimistic: false` for the plug in Zigbee2MQTT: without it, it was "done" six times out of six. One that doesn't answer is "not confirmed" and then unknown.
- **The plug that nobody chose** never gets an order. The broker refuses `house` that one, orders for the sensor, and all requests to Zigbee2MQTT itself. When it asks for everything with a wildcard, it gets only its own topics.
- **Rules:** a rule at a set time turns the plug on, and another one off, within five seconds. After a restart, the "on" doesn't run late. When the plug heats again, it goes off, by the watts that Zigbee2MQTT sends, also when a message repeats them only because the volts changed. A pause in the first heating doesn't turn it off.
- **Water:** one warning, however often the sensor says it. A word about its battery is no "dry". A sensor that is quiet for too long is reported, and unknown.
- **Zigbee2MQTT stops, crashes, and the broker restarts:** everything is unknown at once, and orders are refused. Afterwards what can be asked is known again. What Zigbee2MQTT remembers of the sensor doesn't count, and no device gets an order from before.
- **Somebody else on the same broker,** such as Home Assistant, which itself isn't here: their order shows up in our service, and ours gives none against it. When Home Assistant says that it started, Zigbee2MQTT sends all that it remembers once more, and nothing comes of that.

## Zigbee2MQTT

- `zigbee2mqtt/bridge/request/...` lets devices in, renames them, changes the settings, and can store and run JavaScript. That last part is off in new installs (`advanced.enable_external_js`), but on in old ones whose settings don't mention it.
- Give only the full topics `zigbee2mqtt/urchin-lamp/set`, and `/get` to ask how it is. Never one with `#` or `+`.
- It asks for `zigbee2mqtt/#`, and with the list it gets only what it may read. It runs fine without the rest: the messages for Home Assistant's discovery and its own list of devices are then dropped by the broker, and only MQTT 5 would tell it.
- `topic read homeassistant/status` is for Home Assistant: when that says "online" there, Zigbee2MQTT sends everything again 30 seconds later. Our service doesn't need it.
- With its account as in the list, new devices can be let in only on its own page. That page doesn't go over the broker, so no list guards it. It needs a password (`frontend.auth_token`), and has none unless somebody sets it.
- When a device doesn't take an order, it tries again for about 17 seconds. So a plug that comes back in that time still switches, and `house` shows that as a note.
- Right after an order it says how the device should be now, in the same way as what the device said. `optimistic: false` ends that, as [here](zigbee/configuration.yaml) for the plug.
- It didn't carry out a kept (retained) order at its start. After a lost connection this wasn't tried, so don't keep any.
- Without `filtered_cache: [water_leak]`, a sensor that got wet while Zigbee2MQTT restarted was "dry" again with its next word about the battery. With it, as [here](zigbee/configuration.yaml), nothing is said about water until the sensor does.
- An order for a chosen light can hold any Zigbee command for that light, even a factory reset, but for no other device. A group is all of its members.

## Good to know

- **A name is all that tells devices apart.** A chosen light with a new name isn't heard any more. It still obeys its old name until Z-Wave JS UI restarts. If another light gets a chosen name, that light obeys. The lock didn't, even with a chosen name, because no value of it is in the settings.
- An order that the broker refuses looks like one that worked, unless the sender speaks MQTT 5.
- A kept (retained) order is carried out again at every start of the gateway. An empty message turns a light off.
- `disableOptimisticValueUpdate` has to be on. Without it the gateway reports what it ordered as if the light had said so.
- After a restart the gateway sends what it remembers as if it were new. Only the old `time` in it tells.

## The pretend Zigbee stick

It speaks the serial protocol of a stick with Texas Instruments' Z-Stack 3, over TCP (`serial: adapter: zstack`). So **all of Zigbee2MQTT runs as it is,** down to its driver for such sticks: starting, asking, orders and their repeats, reading the devices' messages, remembering, and MQTT.

What isn't real: the stick's own program, the radio, and the devices. They are in Zigbee2MQTT's database from the start, so nobody ever joins. Their models are made up. For the lamp and the plugs, Zigbee2MQTT works out by itself what they can do, and for the leak sensor [a small converter](zigbee/external_converters/made-up-sensor.js) says it. Real models have converters with ways of their own.

It knows only the few commands that Zigbee2MQTT sends once its network is there. With any other it ends, so nothing goes on with a made-up answer. After a new version of Zigbee2MQTT, that is the first place to look.

`bench.sh tell` plays the world for it as well:

```
experiments/radios/bench.sh tell '{"device": "otter-kettle", "watts": 900}'
```

`wall`, `watts`, `volts`, `wet` and `battery` are what happens to a device. With `"deaf": true` it is out of reach, and with `"stuck": true` it says yes to each order and does nothing.

## Not tried

A real stick or radio, other kinds of Zigbee sticks, letting a Zigbee device in, a Zigbee sensor that sleeps, `sendEvents`, a fade time in an order, a broker with TLS, and battery devices on Z-Wave that sleep. The polls every 10 seconds are for the bench: a real network needs minutes.
