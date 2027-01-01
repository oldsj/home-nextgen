# Design

A small service that runs the parts of a home that must always work: lights, fans, plugs, a door lock, and the few rules they follow. People use it through Apple Home.

**Today it runs a made-up house (`examples/tide-cottage.toml`) with pretend devices.** It listens on its own computer and announces nothing. There is one driver for real devices, for ceiling fans on a Bond, and so far it has only been tried with a pretend Bond. A second one, for lights, plugs and sensors on Zigbee and Z-Wave, has met the real radio programs, but only pretend devices. So has a third, for [lights and plugs on Z-Wave without MQTT](#lights-and-plugs-on-z-wave-without-mqtt).

## What it must do

- Work when the internet, the cloud and every other computer in the house are off.
- Never guess. What isn't known is shown as unknown, and no rule acts on it. Nor is anything known for ever: a device that says nothing for some minutes is unknown.
- Be small enough for a computer with 1 GB of memory, and for one person to look after.

## What it is for

In the end a home should need no other home automation system beside this one. That doesn't mean building everything again. For each thing, the first of these that fits:

1. **Drop it,** if nobody uses it.
2. **The maker's own app,** or its own support for Apple Home.
3. **Something that already runs** by itself.
4. **A small piece here.** That is for lights, fans, plugs, sensors, the lock and their rules, and for telling another service whether a TV is on.

Cameras, thermostats, cars, solar panels and calendars should end at one of the first three.

## The parts

| | Knows about | Doesn't know about |
|---|---|---|
| `crates/bolt` | When the bolt may move, and nothing else. [Proved](#what-is-proved-about-the-bolt) | Everything else |
| `crates/pin` | When a parent's PIN may be looked at, and whether it unlocks, opens a garage door, turns an alarm off or gives a [pass](#passes). [Proved](#what-is-proved-about-the-pin) | The PIN itself, and everything else |
| `crates/rules` | Devices, the other rules, who may do what | Clocks, files, networks, HomeKit |
| `crates/homekit` | Apple's protocol: pairing, encryption, accessories | This house, its rules |
| `crates/tv` | [Whether an Apple TV or a Google TV is on](tv.md), for screen time | This house, and any way to control a TV |
| `crates/zwave-lights` | The chosen lights and plugs on Z-Wave. [A program of its own](#lights-and-plugs-on-z-wave-without-mqtt), beside Z-Wave JS UI | Every other device, and who may do what |
| `crates/house` | Everything else: state, time, drivers, the HTTP API, the settings file | How HomeKit's encryption works |

All reports, orders and ticks go through one place, the hub in `crates/house`, one at a time. The HTTP API and Apple Home both use the hub as a named caller, so neither has a way around the permissions.

A device is a pretend one unless the settings say that it is on a Bond, on Zigbee or on Z-Wave. There is no driver for a real lock, [a real garage door or a real alarm](#a-garage-door-and-an-alarm) yet, so each of these has to say `pretend = true`, or the settings are refused. All drivers sit in the same place, behind the hub. When one ends, by a mistake or a panic, its devices are unknown at once, the log says so, and ["still here"](#warnings-on-a-phone) stops, so that the watcher outside notices. It isn't started again until the service is, because what broke it is still there.

**One mistake in the settings, and the house doesn't start.** That is on purpose: half a house would be harder to notice. So before a change, or a new version, run `house check SETTINGS` with the program that will use them. It reads the settings and the files with keys with the same code as the start, changes nothing, and may run beside the service. What it can't know: whether an address is right, a key still works, and the folder of the state file can be written to. Those only show afterwards.

Apple Home's own files are the exception. When one of them is missing or wrong, the check says no, but the house does start, with its rules and without Apple Home, and tries again every ten seconds. Without the right files for [parents' PINs](#unlocking-with-a-parents-pin) it starts too, and the check only says so.

**In a Kubernetes cluster,** a container and a Helm chart run it: [charts/house](../charts/house/README.md) says how, and what it can't promise. Whoever looks after the service can ask it two things from the same computer, without a key. `house alive SETTINGS` says whether it answers, and `house ready SETTINGS` also whether it is open for Apple Home. No device counts for either.

**SIGTERM or Ctrl-C ends the service at once,** with exit code 0. It waits for nothing: an order that a device already has goes on there, and whoever waits for the answer gets none. The pairing file is always a whole one. After the next start nothing is known at first, as after any other.

## Fans on a Bond

The driver (`crates/house/src/bond.rs`) speaks Bond's [Local API](https://docs-local.appbond.com) to one address from the settings, with nothing in the cloud. It never searches for a Bond. One Bond can be two of our devices, a fan and its light. They share one task that sends one request at a time.

**What is known.** The Bond's own answer to "how are you" is the only source of state.

- We ask every 10 seconds, after every order, and when the Bond pushes a change (over UDP, which Bond calls beta). A push only makes us ask. So one that never comes costs at most ten seconds, and a forged one can't change what we believe.
- When a Bond is silent for 4 seconds, can't be reached, or refuses the token, its fan and light are unknown, and we try again every 5 seconds. An answer that makes no sense, such as speed 9 of 6, is unknown too.
- An order drops a question that is still open, so an answer from before the order can't undo what came of it.

**Orders** go out once and are never repeated by themselves. Whoever asked hears "done" only when the Bond says so and its state agrees. "Not connected" means that nothing was sent, and "not confirmed" that it may have arrived. An order that hasn't left within 4 seconds isn't sent any more, because Apple Home gives up after 5. The answer has to come within 10 seconds of the order. After one that got none, the fan and its light are unknown until the Bond says how they are.

**Speed and brightness.** A fan has a few speeds and Apple Home has percent. 40% on a fan with 6 speeds is speed 3, and it stays 40 in Apple Home until the fan is at another speed. A Bond can't take a speed without turning the fan on. So for a fan that is off we keep the speed and use it the next time it is turned on from here. The same goes for the brightness of a light. A restart forgets it.

**`trust_state = false`: a Bond may only believe.** For a fan with a one-way remote, the Bond doesn't hear the fan. It reports what it last sent, so if somebody used the wall switch or the old remote, its state is wrong and we can't tell. `trust_state` is a setting in the Bond for such a fan when one button is both on and off. With `false`, the usual value, the Bond sends the button even when it believes there is nothing to do. With `true` it does nothing then. So asking twice for "off" can turn such a fan on. We don't change the setting, and the log says when it is `false`. A fan with the Bond built in should know its own state, but only a real one can show that. The first real fan should be one without `trust_state` in its properties.

**The token** opens everything on that Bond, and Bond's API is plain HTTP. Anybody who can read the traffic on the home network can read the token. The settings refuse an address on the internet, redirects aren't followed, and the token is in a file of its own that only its owner may read. Whoever has the address in the settings gets the token, so the router has to keep that address for the Bond.

**The `device` in the settings** has to be the right one. Without speeds it isn't a fan and gets no order, but nothing here can tell one fan from another.

Not there yet: the direction of a fan, its breeze mode, separate up and down lights, a Bond that runs several fans, and a fan with only one speed.

## Lights, plugs and sensors on Zigbee and Z-Wave

We don't speak radio. [Zigbee2MQTT](https://www.zigbee2mqtt.io) and [Z-Wave JS UI](https://zwave-js.github.io/zwave-js-ui/) do, and they stay where they are, beside whatever else uses them. The driver (`crates/house/src/radio.rs`) talks to both through one MQTT broker. It runs lights, plugs, door sensors, leak sensors and thermometers. What it knows about them comes from trying both with made-up devices, Zigbee2MQTT 2.14.4 and Z-Wave JS UI 11.28.1, and from their source. `experiments/radios` does that again at any time, for Zigbee2MQTT together with this service. A real radio was never part of it.

**Exact topics only.** It uses nothing but the topics that follow from the settings:

| | Listens to | Writes to |
|---|---|---|
| Zigbee | `BASE/NAME`, `BASE/bridge/state` | `BASE/NAME/set`, `BASE/NAME/get` |
| Z-Wave | `PREFIX/NAME/VALUE`, `PREFIX/NAME/status`, `PREFIX/driver/status`, `PREFIX/_CLIENTS/ZWAVE_GATEWAY-NAME/status` | `PREFIX/NAME/VALUE/set` |

The settings refuse a name with a wildcard or a `/` in it, and every place where a radio program itself takes orders, because from there somebody could open a lock. They also refuse a lock on a radio, and the door sensor that a lock depends on. What those need is in [the list below](#before-a-real-house).

**That is not the wall.** Whoever may write everything on the broker can open a lock on Z-Wave, whatever our settings say. The wall is the broker's access list: Z-Wave JS UI gets an account that may read only the orders for chosen lights and plugs, and this service gets one with only the topics above. `experiments/radios` has such a list, and proves it with the real programs.

**A name is all that tells devices apart.** When another light gets the name of a chosen one, that light obeys. And a light with a new name goes silent here, but on Z-Wave it still obeys the old one until Z-Wave JS UI restarts. Such an order is "not confirmed", and never "done".

**What the two have to be told:**

- Zigbee2MQTT: `last_seen` (`advanced: last_seen: ISO_8601`), [`optimistic: false`](https://www.zigbee2mqtt.io/guide/configuration/devices-groups.html) for each plug, and `filtered_cache: [water_leak]` for each leak sensor. The reasons are below.
- Z-Wave JS UI: the gateway type "Configured manually", with a topic for each chosen value, and never one for a lock. The payload type "JSON Time-Value". Polling for each light and plug, every minute or two, because over MQTT we can't ask them ourselves without opening the way to the lock. And `disableOptimisticValueUpdate`, because otherwise it reports what it ordered as if the device had said so. We can't see whether that is on.

Without a time in it, no message is believed, and the log says so. Both programs send what they remember in the same way as what they just heard: at their start, and when the broker or Home Assistant is back. Only the time shows whether that was now or an hour ago.

**What is known.**

- A message counts from the time that it says, not from when it came. So whether the broker kept it changes nothing. What is older than our connection doesn't count.
- A light or a plug on Zigbee is asked every minute, and after every change that didn't come from here. On Z-Wave the gateway asks. A sensor on a battery can't be asked. It stays unknown until it says something itself, and `silent_after_minutes` has to be longer than it is ever silent.
- When our connection to the broker ends, or the broker says that a radio program is gone, everything behind it is unknown, and only what a device says after that counts. The same goes for a device that Z-Wave JS UI calls "Dead".
- **We can hear that late, or never.** Until we do, what was known last stays known. When the computer of a radio program freezes or loses power, the broker says so after up to a minute and a half. When Z-Wave JS UI loses its stick, it says so after a minute, and it doesn't mention a shorter loss at all. We notice a broker that hangs after 20 seconds at most.
- The broker may say late that Zigbee2MQTT was gone, when it is long back. So we go on asking, and an answer counts.
- A message that makes no sense, or that is longer than 16 KB, makes its device unknown. Something that isn't MQTT ends the connection.
- When a message says something else than the one before, but from an earlier time, it is old, or a clock was set back. Nobody can tell which, so the device is unknown until its next message.
- An old "dry" or "closed" is worth nothing. An old "wet" isn't the state either, but it does send the [warning](#warnings-on-a-phone), once, because somebody should look. After any "dry", the next "wet" is new. So is one that the broker kept, when it has another time than the last.
- When the broker keeps a "wet" without a time, nobody can tell it from a new one. So after a "dry", it warns again on the next connection. Deleting the kept message ends that: `mosquitto_pub -r -n -t TOPIC`.

**The clocks** of all computers have to agree. When the clock of a radio program is ahead, something old looks newer by just as much: a minute ahead, and a "closed" from 58 seconds ago counts as new. We can only notice it when a message comes from the future, by more than 5 seconds. That one isn't believed, and the log says so. When the clock is behind, everything looks that much older than it is. On Z-Wave a device is then unknown too early, or all the time, and an order is never confirmed when it is behind by more than 5 seconds. On Zigbee, a second message that is newer than the first is still new, whatever the clocks say. Z-Wave JS UI collects its messages while it has no broker, so there that would be wrong.

A clock that is set back does the same as one that is ahead: what a program remembers from before can look new, once the clock passes the old time again. While we stay connected, we notice that. On a new connection we know nothing from before, so we can't.

**What the radio programs make up.** When a sensor says something about its battery, Zigbee2MQTT sends its last "closed" or "dry" along, with the new time. That is wrong if the sensor's last change never reached Zigbee2MQTT, such as during its restart, and nothing in the message shows it. With `filtered_cache: [contact]` for a door sensor, or `[water_leak]` for a leak sensor, Zigbee2MQTT says "closed" or "dry" only when the sensor did. Then it is unknown after a restart until the sensor says it again, here and in everything else that listens. A door that a lock depends on will need that, and every leak sensor should have it.

For a leak sensor it has a price. Until the sensor has said something about water, a word about its battery is no sign of life here. So after a restart, one that speaks of water only when that changes is [called quiet](#warnings-on-a-phone), although it would still notice. That is on the safe side: it also finds a sensor that never says anything about water. Zigbee2MQTT tells only a few models to repeat it by themselves, within about 18 hours, and then `silent_after_minutes` has to be longer than that. With any other, a damp cloth ends it.

On Z-Wave each value has its own time, so one about the battery says nothing about water. But Z-Wave JS can say "dry" by itself, as if it were new: when it knows nothing about the sensor yet, such as after its store folder was lost, and for some models 5 minutes after an alarm. Nothing in the message shows it. It doesn't do that with "closed".

**Thermometers.** Each `temperature` on a radio needs `unit = "celsius"` or `unit = "fahrenheit"`. There is no default. If the message includes a `unit` that disagrees, the reading is unknown. Check the first reading against the radio program. A number alone can't tell us that the setting is wrong.

- On Zigbee2MQTT look up `temperature` under [Exposes](https://www.zigbee2mqtt.io/guide/usage/exposes.html#numeric), usually °C. [Some devices](https://www.zigbee2mqtt.io/devices/KCTW1Z.html) have a separate `temperature_unit` for their own display. As with a door, Zigbee2MQTT can send the last reading again with a new time when it hears about the battery.
- In Z-Wave JS UI give **Air temperature** under **Multilevel Sensor** a topic of its own and check the unit there. [JSON Time-Value](https://github.com/zwave-js/zwave-js-ui/blob/master/docs/usage/setup.md#gateway) gives us only the time and the number.

The API shows whole degrees, such as `{"fahrenheit": 69}`. A pretend thermometer starts at 69 °F. To set the one in the Den, send `POST /pretend/den-air` with `{"fahrenheit": 80}`. The state is `"unknown"` when the radio sends something other than a number, the reading falls outside −60 to 160 °F before rounding, the thermometer goes quiet for longer than `silent_after_minutes`, or the computer sleeps. No warning goes out. A thermometer takes no orders, runs no rule and can't have a `homekit_id` yet.

The first reading rounds to the nearest degree. After that the display holds until the reading is at least 0.75 °F away. So 69 goes up to 70 at 69.75 and comes back down at 69.25. Readings in between keep it fresh without sending another event on `/changes`. After a gap the first reading rounds afresh.

**Orders** work as on a Bond: once, never repeated, and only to a device that was heard not long ago, and since its program was last gone. "Done" is only what the device itself says afterwards, within 10 seconds. While a light fades to its brightness, we wait. A device that says nothing at all after an order is unknown.

- On Zigbee, "done" needs a question. Right after an order, Zigbee2MQTT says how the device *should* be now, and that looks like any other message. So we ask, and only what comes in newer than the question counts. A device that can't be asked never confirms anything, so it doesn't fit here. Two gaps are left. The answer to a question from before the order can come so late that it looks like one from after it. And whatever a device sends by itself after our question looks like the answer, together with what is only assumed: the power that a plug measures, or anything else that a light says. With `optimistic: false` for the device in Zigbee2MQTT, nothing is assumed. **Every plug that measures power should have it:** on the bench, one that did nothing and went on telling its volts was "done" every time without it, and never with it. For a light with brightness it doesn't help: a new brightness is never confirmed then.
- **On Zigbee, "not confirmed" doesn't mean that nothing happens.** When a device doesn't take an order, Zigbee2MQTT tries again by itself, on the bench for 17 seconds, and we stop waiting after 10. So a plug that comes back just then still switches, after somebody heard that it failed. Then its new state is shown. An order that the broker gets while Zigbee2MQTT is frozen is carried out when it goes on, on the bench 20 seconds later. Nothing here can take an order back. After a stop or a crash of Zigbee2MQTT, or a restart of the broker, no old order came through.
- On Z-Wave, the gateway asks the device again by itself. An order that got lost looks the same as a slow one.

A ping follows each order. Without an answer to it in time, the connection ends, and what hasn't left this computer by then is thrown away. What a broker that hangs already has, it may still pass on later. An order that the broker's access list refuses looks like one that nobody confirmed.

**Brightness** is 1 to 100 here, 0 to 254 on Zigbee and 0 to 99 on Z-Wave. As with a fan, the number that somebody asked for stays. A brightness for a light that is off is kept until it is turned on from here.

- On Zigbee, the light is asked right before, and the order itself says that it mustn't turn anything on.
- Z-Wave has no such order: every brightness turns the light on. So it depends on what was last heard. When somebody turned an old dimmer off by hand and it didn't tell, a brightness turns it on again, until the gateway asks it the next time.
- A Z-Wave dimmer that is off doesn't tell how bright it was. It is shown with the brightness that it comes on with from here: the last one that we know, or full.

**The broker needs a limit** for how long a message may be. In Mosquitto that is `message_size_limit 1000000`, so 1 MB. We don't keep a long message, but it has to come through all the same. While a huge one does, no answer to our ping gets here, and the connection ends. If the broker keeps that message, this happens again on every new connection. With the limit, Mosquitto drops the message and nobody is cut off. Its log recommends `max_packet_size` instead. That one cuts off whoever sends too much, which can be the radio program.

**The password** goes over the network in the clear, like a Bond's token, and the same rules hold for it and its file.

**Our own MQTT client** (`radio/mqtt.rs`) is small on purpose. A library keeps what it couldn't send and sends it after a reconnect, and then a light comes on minutes after somebody asked for it.

Not there yet: color, groups, a wall switch with two buttons, and fans on a radio.

## Lights and plugs on Z-Wave, without MQTT

Over MQTT, [the broker's access list](#lights-plugs-and-sensors-on-zigbee-and-z-wave) is the wall between this service and a lock on Z-Wave. Here is a second way to the lights and plugs, with the wall in a small program of our own, and then Z-Wave JS UI needs no MQTT for them. `crates/zwave-lights` runs on the same computer as Z-Wave JS UI, or in the same pod, and has no words for anything but the lights and plugs in its own settings.

```
Z-Wave JS UI  <-- WebSocket, on 127.0.0.1 only -->  zwave-lights  -- calls, TLS 1.3 -->  house
```

It opens no port. Its settings say which node is which light, and ours don't know any node numbers. [examples/zwave-lights.toml](../examples/zwave-lights.toml) explains them.

**What it can do at the worst** is all in one file, `guard.rs`. Only that file holds the connection to Z-Wave JS UI, and only there can a light be let through, or a command be made. The rest of the program gets something that it can only read from, and the compiler refuses everything else. So a mistake there can show a light wrong or turn one on, and can't reach another node, unless it opened a connection of its own. The file keeps to this:

- There are five things to say: two at the start (`initialize`, `start_listening`), a level from 0 to 99 for a dimmer, on or off for a switch, and the question how one of them is (`node.poll_value`). A test compares the full text of each.
- A node number comes only from the program's own settings. Our service says names, and a name that isn't there is nobody.
- Each node is looked at first, and again whenever Z-Wave JS gives it anew. It gets nothing when it is another model than the settings say, when it is no dimmer or switch, when it doesn't list what it can do, or when it has anything to do with locks, codes, doors, garage doors, blinds or valves. The log says why, and the others go on. When a value of a lock turns up later, that counts at once.
- There is a tenth of a second or more between two commands. Over a longer time there are two each second, for all lights together, and up to 60 can be saved up for a busy moment. Half of those are only for orders, so a light that goes on and off all the time can't use them up. However many orders come, the radio stays free for others. `lights.rs` sees to it that no more than two are open at a time.

That is about this program only. The WebSocket server [gives full access to Z-Wave JS](https://github.com/zwave-js/zwave-js-ui#readme) to whoever reaches it. So in the settings of Z-Wave JS UI, **Server Host** should be `127.0.0.1`.

**What no setting can change:** in a pod, the program shares its network with Z-Wave JS UI, and no rule of the cluster comes between the two. So this code is all that keeps it from a lock there. Name its image by its digest, and then only the build that you chose runs.

**What it can't know:** a relay that opens a garage door says the same about itself as a plug. Only the settings protect there, so never name one in them.

**The first answer of Z-Wave JS holds everything about every device,** a lock's codes too. It goes into one piece of memory, at most 8 MB. The program takes out the few numbers and words that the guard needs, and wipes the rest. Nothing of any message gets into the log, also not in an error.

**Who may talk to whom.** Both sides show a certificate, and rustls checks them with its own rules. `zwave-lights new-keys FOLDER` makes both files at once, from a root that is only for these two, and throws the root's key away:

```sh
mkdir -m 700 keys && cargo run -p zwave-lights -- new-keys keys
```

`house.pem` goes beside our settings, and `zwave-lights.pem` beside the program's. Both hold a key, so only their owner may read them (chmod 600). Otherwise our service doesn't start, and the program has no connection. They don't run out. When one is lost or somebody saw it, make both anew.

There may be only one copy of the program. While one is connected, a second one is sent away, and the log says so. So in a cluster, the old one has to end before the new one starts (`strategy: Recreate`).

**Turning it off** needs no restart. With `stopped = true` at the top of its settings, the program ends both connections, and asks and sends nothing more. One or two commands that Z-Wave JS has already taken are still carried out. Every ten seconds it looks at its settings and its keys, or at once when it gets a SIGHUP. When one of the files says something else, it starts anew with that. So a light can be added or taken away in the same way. No order from before is left then, and every light is unknown until it has answered. Only the limit of two commands a second goes on.

The program doesn't end when a file is missing or wrong. It has no connection then, says why in the log, and looks again. That also goes for settings that were right before: whoever makes a typing mistake in `stopped` wants it off. So try a change with `zwave-lights check` first.

In a cluster, mount the settings as a folder, straight into this container. A file that is mounted with `subPath` [never changes in the pod](https://kubernetes.io/docs/concepts/configuration/configmap/#mounted-configmaps-are-updated-automatically), and neither does one that an init container copied. In a folder it takes a minute or more until a change is there. The keys need such a copy, because the group may read the files of a Secret, so new keys need a restart.

**Where we listen** (`listen` in `[zwave_lights]`) is one address of this computer. A pod that is on a home network, too, needs more. It doesn't know its own address in the cluster beforehand, and Linux takes what is for that address from every network that it is on. There, `only_on = "eth0"` names the interface of the cluster, and then `listen` may be `0.0.0.0:8770`: whoever comes in on another one gets no answer. That works on Linux only, and elsewhere the service doesn't start with it. Without `only_on`, it refuses `0.0.0.0` and `[::]`.

**What is known.**

- A light is known when it answered a question, and only then. What Z-Wave JS remembers or says by itself can be [its own guess](../experiments/radios/README.md#the-pretend-z-wave-devices), so that is only a reason to ask at once. This way a tap at the wall shows up here in a moment, if the light tells. On the bench that takes an eighth of a second, and with a real radio somewhat longer. Some lights say where they go before they are on their way. So as long as the answer doesn't agree with what Z-Wave JS said, the light is asked again, less and less often, for about 20 seconds.
- Besides that, each light is asked every ten minutes, one after the other. One that changed and didn't tell is shown wrong until then. So is one that told while the stick was gone for some seconds, because Z-Wave JS doesn't mention that.
- While the program says that it is there, every two seconds, what a light said last still counts. So `silent_after_minutes` changes nothing for these.
- One that doesn't answer is unknown, and so is one that Z-Wave JS calls dead. Each try holds up all the others for some seconds, a lock too. So it is asked again after ten seconds. When it doesn't answer then either, nobody asks it for a minute, whatever it says by itself. After that it is asked when it says something or Z-Wave JS says that it is back, and otherwise every ten minutes.
- Everything is unknown at once when a connection ends, when the stick doesn't work, or when the radio hasn't answered for 15 seconds. Answers that come late don't count then. Once it works again, every light is asked anew. When the program itself is silent, all that takes six seconds.

**Orders** go out once and are never repeated. An order is "done" when the light itself said so after it, within eight seconds. One more or less is close enough, because some dimmers round. That a message was delivered is no "done". Of several orders for one light, only the newest waits.

An old order never leaves. The program's own clock, which nobody can set, comes with each sign of life, and every order says by when on that clock it has to be gone: four seconds after somebody gave it. What is later than that, or from before the connection was lost, is dropped. And right before each command, Z-Wave JS UI has to answer a ping, so nothing waits in the mailbox of a program that hangs. A small gap is left: an order can still be carried out late when the radio program hangs at that very moment, or the computer that both run on. For a light that is good enough.

**Brightness** is 0 to 99 on Z-Wave, and every level turns a light on. So a brightness alone for a light that is off is kept until somebody turns it on from here, as over MQTT. When the light spoke more than ten seconds ago, it is asked first. A dimmer that is off is shown with the brightness that it comes on with from here: the last one that we know, or full.

`experiments/radios/bench.sh lights` tries all of this with the real Z-Wave JS UI and pretend devices, a lock among them. A real radio was never part of it.

Not there yet: anything but lights and plugs, the watts of a plug, and a dimmer or switch with several parts. Only the first one is used.

## The rules

**At a set time** (`[[timed]]`), a rule turns fans, lights and plugs off, or on, every day or on chosen days, in the time zone that the settings name. It can never reach the lock, a garage door or an alarm: what such a rule gives is an order for a fan, a light or a plug, and the settings refuse anything else.

- **Off** tries every minute, for ten minutes, until the device is known to be off. From then on it leaves the device alone, because someone may want it on. It doesn't start later than that either, and when it gave up, that is a [warning](#warnings-on-a-phone). Something that someone turns on in the first of those minutes is turned off once.
- **On** may heat something, so in doubt it does nothing: rather no hot water than an empty kettle that heats twice.
  - It begins at most once a date, and only when the service saw the time come. After a start, a sleep or a clock that jumped, a time that has passed is skipped.
  - Only a device that is known to be off gets an order. While it goes on saying "off", it gets another every minute, for ten minutes.
  - It is over for the day as soon as the device is known to be on, somebody else gives it an order from here, or nothing is known about it after an order. In that time it could have been on and off again.
  - Giving up is only a line in the log.
- **A plug that a rule turns on needs a rule that turns it off,** later on each of the same days, and not at a time that the clock skips in spring. The settings refuse it otherwise. They also refuse two rules for one device within ten minutes.

**That is no safety switch.** When the service or its computer is down for the whole ten minutes of an "off", or the clock isn't right by then, the plug stays on until the next "off". For a plug that some rule turns on, that is a [warning](#warnings-on-a-phone), once, as soon as it is known to be on later on that date. It gets no order, because by then somebody may want it on. So nothing belongs on such a rule that is dangerous when it stays on: it has to turn itself off, too. A rule for what is [on for too long](#the-rules) makes that time shorter, and is no safety switch either.

- After midnight nobody asks about the day before. When the service comes back only then, or knows nothing about the plug until then, a plug that stayed on is on until the next "off", without a warning. An "off" at 23:50 has no time left for one at all.
- After a restart, nobody knows whether the "off" worked that day. So a plug that somebody turned on again since then gives a warning too.

Nothing is remembered over a restart. So in the night when an hour comes twice, a restart between the two makes an "on" in that hour possible a second time.

**When a plug heats again** (`[[heats_again]]`). A machine with a warming plate heats once because somebody wants it, and later again and again, to keep warm what nobody drinks. The next time it starts, this rule turns its plug off. The plug has to say how many watts it uses, and the settings name three numbers: from how many watts it heats, for how many seconds that has to last, and for how many minutes the plug must have been on before a start counts.

- Only a new start counts: the watts were known to be below the limit, and then weren't. So a first heating that takes longer than the minutes isn't cut off. But one with a pause in it is, when it goes on after the minutes are over. So they have to be longer than the whole first heating, pauses included.
- Without knowing the plug and its watts, it gives no order. After a gap, a sleep, a restart, or an order from a person, the minutes start over. The time of day doesn't matter, so neither does a clock that isn't right yet.
- It can only turn off, and only a plug. It tries up to five times, a minute apart, and then gives up with a [warning](#warnings-on-a-phone). It leaves the plug alone as soon as it is off, or a person gives it an order.
- It can stand beside rules at a set time for the same plug. An "on" whose time comes after this "off" still turns the plug on, and the minutes start over.
- **The watts stay inside.** Only this rule gets them. They aren't in the API, in Apple Home or in the log.

It saves some power, and can't promise more. The watts come from Zigbee2MQTT, as `power`, and only for a plug that a rule names:

- Every message holds the last watts that Zigbee2MQTT remembers, with a new time, whatever the message is about. So nobody can tell old watts from new ones that didn't change. Some plugs say them only after a change, some minutes late, and some only when Zigbee2MQTT asks. The rule needs to hear them again once the seconds are over, if only because the plug said its volts, or answered our next question about on or off. So "off" can come up to a minute late. We don't ask for the watts: many can't be asked, and an answer about the watts would look like one about an order.
- So a short heating can be missed. And when "the watts are low again" got lost, a short one looks long, and the plug goes off for that.
- `null`, text, less than nothing and more than 20,000 are unknown. The plug itself stays known. A plug that never says its watts is never turned off, and nobody is told.
- Not on Z-Wave: there the watts have a topic and a time of their own, and nothing here listens to that yet.

**When something is on for too long** (`[[on_too_long]]`). This rule turns a fan, a light or a plug off when it has been on for `after_minutes`, whoever turned it on. So it also catches what an "off" at a set time missed, and what somebody turned on by hand and forgot. It can only turn off, and the settings refuse any other kind of device, two such rules for one device, and less than 5 minutes or more than a day.

- The time counts from when the device was first known to be on. Only "off" ends it. A gap in which nothing is known doesn't, or a device that is often silent would stay on for ever. The price: when somebody turns it off and on again by hand, all within one gap, it goes off too early, maybe as soon as it is heard again. That takes a gap of more than `silent_after_minutes`, and turning it on once more gives it the whole time.
- An order from here to turn it on starts the time over, and so does one for another speed or brightness, because somebody is using it. An automation in Apple Home counts as a person, too. An order to turn it off changes nothing: if it gets lost, the device is still on.
- It gives an order only while the device is known to be on. It tries up to five times, a minute apart, and then gives up with a [warning](#warnings-on-a-phone). After that it begins again only when the device was off or unknown, or a person wanted it on.
- After a restart, a sleep or a jump of the clock, the time begins with the first "on". So a service that starts again more often than that never turns anything off. Apart from such a jump, the time of day doesn't matter.
- It can stand beside the other rules for the same device. An "on" at a set time only goes to a device that is off, so the time starts over with it. When the minutes are shorter than the time until the "off" at a set time, this rule comes first.

It is no safety switch either: it needs this service, the radio program or the Bond, and the computers that they run on. What is dangerous when it stays on has to turn itself off.

**A clock that isn't right yet.** A small computer without a battery for its clock doesn't know the time after a power cut. It goes on from an old time, which looks fine, until it has asked the network. `clock_is_set_file` names a file that exists from then on, such as the one that systemd-timesyncd makes. Until it is there, no rule at a set time runs. The log says so once, and once more when they begin. Without the internet they never begin. Without the setting, the clock is trusted from the start.

When the clock is set, it jumps, and that looks like a sleep. Everything is unknown until each device speaks again, also for whoever asks first after it. Orders on their way are dropped, auto-lock starts its delay again, and a leak sensor gets its whole quiet time again. An "off" still runs if its ten minutes aren't over, and an "on" whose time has passed is skipped. Before that, what a radio program says can come from "the future", and then it isn't believed. A warning may not get out either, because TLS needs the right date.

**Auto-lock.** Lock the door when, for the whole delay and without a break, the door was known to be closed and the bolt was known to be unlocked. What follows from that:

- An open or unknown door means no order, and stops one on its way. A sensor that is silent for too long is unknown.
- After a restart nothing is known, and the delay starts again. So it does after a gap in the reports, a clock that jumps, or a person's order.
- After three orders in a row that didn't lock, or a jam, it stops and raises an [alert](#warnings-on-a-phone). A restart gives it three new tries.
- No rule can unlock. Only a caller with that permission can make such an order.

**People.** Someone may lock while the door is unknown, so that a dead sensor battery can't stop them locking up at night. They can't lock while the door is known to be open. Unlocking is never refused because of the door. Apple Home doesn't say whether a person or one of its own automations asked, so it always counts as a person.

**An unlock is for now.** When its driver hasn't taken it within 4 seconds, it is over, and the bolt never hears of it. When the service stood still for some seconds, because the computer slept or the program hung, an unlock that comes in the next 2 seconds is refused, because nobody knows how old it is. Whoever asks can ask again right away. An order to lock may be late. How long the network held an order back before that, only Apple Home's timed orders can tell.

A bolt that is already moving can't be called back. If the door opens in that second, the bolt comes out anyway.

**Once a driver took an unlock, a "locked" from before that counts for nothing.** The bolt may be in by then. So it is `unknown`, in the API and in Apple Home, until the lock says something newer. With every unlock it is so for a moment. When the lock stays silent, the time below runs until somebody hears of it. An older "unlocked" after an order to lock does count: it is the careful answer, and auto-lock goes by it.

**An open door isn't locked,** wherever the bolt is. And when the bolt was out in an open door and the sensor then says "closed", the door may only be leaning on its bolt. So from then on a bolt that is out counts as unlocked for everybody, until it was known to be unlocked once: the API says "unlocked" with `"bolt": "may_not_hold_door"`, and Apple Home shows "unlocked". A person's order to lock is answered with "unlock it once, then lock again". That is also what it costs when a door sensor flickers while the door is locked, or when its "closed" arrives only after the "locked" of somebody who turned the bolt by hand. Before a real lock, that delay has to be measured and allowed for. A restart forgets it.

**When the door isn't known to be locked for too long,** somebody hears of it, whatever the reason: a sensor or a lock that is silent, a door that stands open, a clock that jumps all the time, a driver that ended, or no auto-lock. "Locked" means that the door is known to be closed and the bolt known to be locked, that no driver took an unlock since the lock said so, that the door doesn't lean on the bolt, and it only counts once that was so for a minute without a break. The time is `alert_after_minutes` of the lock:

- Auto-lock's delay and 120 more if it says nothing.
- At least 10 more than the delay, so that all its tries come first.
- At most 12 hours together with the longer `silent_after_minutes` of the lock and its door sensor, because until then a silent one is still believed. So no whole night goes by without a word.
- Apart from a locked door, only a restart starts it over. It stands still while the computer sleeps, and goes on after that.

When a person's order to lock fails, there is no waiting: somebody hears of it at once, each time. The API shows both under `needs_a_look`, beside a jam and an auto-lock that gave up, which are under `alert`. Neither hides the other. Nobody notices a door sensor that is stuck at "closed", or a lock that says "locked" and isn't.

## What is proved about the bolt

`make prove` has a prover, [Verus](https://github.com/verus-lang/verus), check the code in `crates/bolt`. These eleven promises hold for every sequence of events, every time and every setting, not only for the tested ones. They have the same numbers in `crates/bolt/src/history.rs`:

1. An unlock comes only from a person's order to unlock, and once.
2. A rule orders only after the whole delay with the door known to be closed and the bolt known to be unlocked, no person's order in it, and no report that said otherwise.
3. A rule's order lives only while the door is known to be closed. A person's order to lock never lives while it is known to be open.
4. There is at most one order. Each ends once, before the next one, and at the latest with the first event after its time is up.
5. A person hears "done" or "jammed" only because of something the lock said after its driver took that order, and only while that is what is known. As soon as the lock has said so, the order is over.
6. After three orders of a rule, or a jam from after the bolt was last locked or the door open, there is no other until the bolt is locked or the door open. There is an alert at once for a jam, and for the three as soon as the last is over and no other order is on its way. Otherwise there is none.
7. When 2 holds, no other order is on its way and there are tries left, the order does come. Doing nothing would keep the promises before this one.
8. After a sleep, or a clock that was set back, no order from before it is on its way.
9. An order that ends in another way than in 5 gives the true reason: its time is up; it would lock, and the door is known to be open, or for a rule's order, wasn't known to be closed all the time or a report said otherwise; a person gave the next one; or it is from before a sleep or a clock that was set back.
10. A person's order always goes out, unless it is to lock and the door is known to be open.
11. When the door wasn't known to be locked, for a minute without a break, at any moment of the time in the settings, somebody should look, whatever the alert of 6 says. And at once when a person's order to lock fails, unless a person gave the next order. Both last until the door is known to be locked for that minute, and no longer. A bolt that was out in an open door doesn't count until it was known to be unlocked. And once a driver took an order to unlock, a "locked" from before that doesn't count either. No sleep, no clock that is set back, no silence and no shorter "locked" starts the time over.

"Known" means what the newest report says, if it isn't too old, isn't from the future, and nothing was thrown away since. "Three" is the number of tries in the settings. `history.rs` says all of this once more, exactly, in terms of what happened and not of what the code remembers.

Six details:

- A "locked" from before an unlock that a driver took counts for nothing in 11, and nobody is shown it any more. For everything else it counts as what the lock did say: auto-lock gets its new tries from it, the alert of 6 ends with it, and a bolt that was out in an open door still was. Otherwise auto-lock would lock less often, and 11 would miss a door that leans on its bolt.
- Time alone tells the code nothing. When the last "closed" gets too old, a rule's order ends with the next event, and the hub sends one every second. The same goes for an order whose time is up.
- "Last locked or open" is the time of the report that said so. So a late report of a jam can give an alert although the door stayed open after it: rather too often than too rarely.
- A bolt that is known to be jammed counts as jammed now, even when that report is older than the door's last "open".
- With no tries at all in the settings, the alert comes with the first event.
- An open door ends the alert of 6, because then there is nothing to lock. It never ends what 11 says.

**What isn't proved:**

- That these are the right promises, and enough of them. People have to read them.
- The hub's part: who asked, the time stamps, a sleep, the right door, the number of tries, the times in the settings, that a late unlock isn't handed over and one right after a sleep is refused, an event every second, a look at the clocks before anybody reads, that it keeps one keeper from start to end, and that a driver gets a live order once and one that has ended never. That is tested.
- The drivers, and what the lock and the sensors say.
- `rules::lock`, the way in. It only turns times into numbers and orders into `BoltOrder`s and back. Without a person's order it can't make an unlock, whatever `crates/bolt` says.
- The prover itself, and the compiler.

**To change the code there:** change it, then the same step in `proof.rs`, and run `make prove`. When it says no, the line it names is the promise or the step that doesn't hold any more. A stricter promise is always fine. A weaker one is the owner's decision, never a way to get a proof through. Nothing may be assumed or switched off: `tools/prover/prove` refuses that. Only `step` may change a keeper. Another function that spoils what it remembers is refused. One that starts it anew, or makes up an event, isn't, so a reviewer has to catch that. Somebody who didn't write it reads every changed line in `history.rs`. More is in [tools/prover/README.md](../tools/prover/README.md).

## What is proved about the PIN

`make prove` checks `crates/pin` in the same way. Its guard never sees a PIN: it says when somebody may look at one, and hears whether it was right. These seven promises hold for every sequence of events, and have the same numbers in `crates/pin/src/history.rs`:

1. An unlock comes only from a right PIN, with a ticket that was given out to this screen and for unlocking this lock at most 30 seconds ago. In the same way, a [garage door](#a-garage-door-and-an-alarm) opens and an alarm goes off only with one for just that and for this same device, and a [pass](#passes) comes only from one with a ticket for a pass for this purpose. So no ticket for one of these four ever gives another. Each ticket is good for one try, so it gives one thing, once. The answer says how many were wrong since the last right one.
2. After every fifth wrong PIN in a row, all screens together and whatever they were for, nobody looks at the next one before a pause is over: 15 minutes, then twice as long each time, up to a day. Only a right PIN starts the count over. Beside that, each screen has a count of its own. After every fifth wrong PIN in a row from one screen, nobody looks at the next one from there before such a pause is over, and only a right PIN from that same screen starts its count over.
3. In a pause nobody looks at a PIN, not even at a right one, and there are no tickets: in the house's pause for no screen, and in a screen's own not for that one. The answer says how long the longer of the two still is, and nothing else.
4. A sleep, or a clock that was set back, gives no new tries and makes no pause shorter, neither the house's nor a screen's own. After it, no ticket from before is good, and a PIN that was being looked at gives nothing.
5. Before anybody looks at a PIN, what has to be saved already counts it as a wrong one, for the house and for its screen. So pulling the plug gives no free try.
6. Every answer is true, and nobody is refused without a reason: outside of the house's pause and its own, a screen gets its ticket, a PIN with a good ticket is looked at unless somebody is looking at another one, and a right one gives what its ticket was for if that took no longer than the ticket is good. After a wrong one, the answer says how many more there can be before the next pause, whichever of the two comes first. Doing nothing would keep the promises before this one.
7. A restart gives no new tries and makes no pause shorter, neither for the house nor for a screen, wherever it comes in between, as long as 5 was saved before each look and each screen gets its own count back.

**A pause counts only time that has passed for sure,** while the service runs. So a sleep makes it longer, and after a restart it goes on from what was saved last.

**How many tries that is:** whoever has a stolen screen gets fewer than 1,900 in a year, of a million PINs, whatever the parents do on the others. With two parents' PINs, that finds one with a chance of about 0.4%. Two stolen screens give up to twice as many.

A right PIN on the same screen is another matter. It starts both counts over, so the next pauses are short ones again. Where parents type a right one ten times a day, evenly spread, somebody with the best timing gets up to 190 tries a day on that screen. In a year that finds one of two PINs with a chance of about 13%, if nobody does anything about the wrong tries that they are shown each time. A right one for a [pass](#passes), the garage door or the alarm starts the counts over just like one for a door, so everything that parents often type a PIN for also makes guessing on that screen easier, for the door too: with 20 right ones a day it is about 280 tries a day and 19% a year, and with 48 about 430 and 29%, or up to 550 and 36% if they come at the worst times. That has to get better before a real door: see [below](#before-a-real-house).

**Anybody at a screen can keep the pad closed.** One pause is a day at most, but five wrong ones after each keep it closed for good. A right PIN on another screen, if it comes before the next five, makes the house's next pause a short one again, but not that screen's own. So a screen where a child plays with the pad can stay closed for a day while the others work again. Its own count never fades: where nobody types a right one, wrong ones from months ago still make the next pause longer. When all are closed, what is left is whoever may `unlock` without a PIN (Apple Home only if the settings allow it that), the key, and the inside, where the bolt turns by hand.

**What isn't proved:**

- That these are the right promises, and enough of them. What they allow is above. That is why whoever types a right PIN hears how many were wrong before it, and the log has each.
- The way in, `rules::pins`: which screen, lock and purpose it is, and the times. The guard knows a screen only by its number. That each gets its own count back by its name, and that one that is gone from the settings keeps it, is tested. That an unlock with a PIN needs the guard's word is a matter of types: nothing outside of `crates/pin` can make that word or copy it, and without it, `crates/rules` can only make an unlock for a caller who needs no PIN. The words for a garage door, an alarm and a pass are each another type. There is no other way to a pass, to a garage door that opens, or to an alarm that goes off.
- Everything else around it: that a ticket's number is new and nobody can guess it, that the PIN is compared rightly, that nobody begins to compare it once the look is over, that the file is saved before somebody looks and never goes back to an older one, that a newer order beats an older PIN, what becomes of an order to a garage door or an alarm, that there is one guard for the whole house, and that it hears of a sleep. That is tested: see [below](#unlocking-with-a-parents-pin).
- How long a pass is good, and what ends it: `rules::passes` and what `crates/house` does around it. That is tested.
- That a PIN is a secret. Somebody who watched it being typed needs only a screen.

## Warnings on a phone

Eight things need a person, wherever they are. Each is one short text, sent through a message service that the settings name, such as an ntfy server.

| What | When | The text |
|---|---|---|
| Water | A leak sensor is wet | "Kelp sink: there is water." |
| The lock | The bolt jammed, auto-lock gave up, a person's order to lock failed, or the door [wasn't known to be locked for too long](#the-rules) | "Barnacle bolt needs a look." |
| A quiet leak sensor | It has said nothing, or [nothing about water](#lights-plugs-and-sensors-on-zigbee-and-z-wave) since a restart, for as long as the settings allow. With an empty battery it wouldn't warn either | "Kelp sink went quiet. It wouldn't notice water now." |
| Something that stays on | An "off" at a set time gave up on a fan, a light or a plug. Or nobody was there at that time, and a plug that a rule turns on is still on. The same text comes when a plug that heats again, or something that was on for too long, didn't turn off | "Gull fan may still be on. A rule couldn't turn it off." |
| Apple Home | It is in the settings, and hasn't been able to reach the house for ten minutes, such as when the network interface or a file is missing | "Apple Home can't reach the house." |
| The home hub | The settings say that there is one, somebody is paired, and nobody has been connected for half an hour, although the bridge is open | "Apple Home's hub doesn't reach the house." |
| Screen time | [The app](#telling-a-screen-time-app-about-a-tv) hasn't taken the state of a TV for ten minutes | "Screen time may be wrong. The app doesn't hear from the house." |
| A device that is gone | The settings have `gone_after_hours`, and a fan, a light or a plug has been unknown for that long without a break | "Gull fan hasn't answered for a day." Or, for many, "Gull fan and 12 others haven't answered for a day." |

**No text says who is home.** So there is none about a door, none that says whether it is locked, and none when something is over, because then somebody was there. When a warning comes can still say a little: a bolt that jams was moving, and with the one about screen time, some TV went on or off, went silent or was heard again. It doesn't say which.

**A text stays until it is delivered.** After trouble it tries again every 30 seconds, the most urgent first. One about the lock, a quiet sensor, Apple Home, the home hub, screen time or a device that is gone is dropped when that is over before it went out. After it was delivered, the same text about the same device waits for ten minutes, later and not never. So a sensor that changes all the time gives a text every ten minutes at most, and it never holds up or pushes out one about something else. When the service takes a text but its answer gets lost, the text comes again. A restart forgets what was waiting: a wet sensor and a jam are noticed again, something that a rule couldn't turn off isn't, apart from a plug that a rule turns on, and what is on for too long once more. It also gives a quiet leak sensor and a device that is gone their whole time again, as does a jump of the clock.

**The one about Apple Home** means the same as `house ready`, and that the bridge itself has started. The service looks once a minute. Ten minutes, because a restart of the service takes seconds, and one of the computer or the router a few minutes. After a start the time begins again. A service that starts again and again never gets that far, but then "still here" stops. It comes once, until Apple Home was there again. It can't know whether a phone really finds the bridge, only that the bridge is open on its address.

**The one about the home hub** is for the rest: the bridge is open, and still nobody gets in. A home hub keeps a connection open all the time, and a connection stays open only for somebody who is paired and has proved it. The service looks once a minute whether there is one. Half an hour, because a restart of the hub or the router takes some minutes and an update of one can take longer, and the rules go on without it. The time begins with the start of the bridge, so the text also comes when nobody came at all. It begins again after a sleep or a jump of the clock, and while the bridge isn't open or nobody is paired. A hub that lost its power still counts for some minutes, until its connection ends.

**It is off unless `[homekit]` has `home_hub = true`,** and that is only for a house with a hub. The bridge can count connections, but it doesn't say whose they are, so a phone looks the same as a hub. In a house with only phones, the text would come half an hour after the last one left. With a hub that works, phones make no difference. While the hub is out, a phone that is connected puts the text off, so then its time can still say a little. But it doesn't come again after each visit: once it was told, somebody has to be connected for half an hour without a break before there can be another. After a restart of the service it comes once more if there is still no hub.

**The lock's text comes each time that something begins,** even when something else is still wrong with it, and for each of a person's orders to lock that fails. While the door goes on not being known to be locked, it comes again every 12 hours.

**The one about a device that is gone** is off unless `[warnings]` has `gone_after_hours`, from 1 to 168. 24 is a good start. It is for what gets orders: fans, lights and plugs. The lock and leak sensors have warnings of their own. Doors, garage doors, alarms and thermometers have none, and a text about a door could say who is home.

- It is the least urgent one. In each round it goes out after all others.
- When a broker or a radio is down, many are gone at once. So once the first has been gone for long enough, the text waits ten minutes more, and then it is one for all that are.
- It comes once each time that a device is gone, and at most once a week for the same device, or a lamp with a switch on the wall would bring one again and again. One that came back and then dies for good is told when that week is over.
- A lamp that is off at a switch on the wall counts as gone too. So its text can say that nobody turned it on there for that long. Who doesn't want that leaves the setting out.
- Nothing is stored. The time begins again with a start of the service, and after a sleep or a jump of the clock. **With a restart each day, 24 hours are never over, and the text never comes.**

**A silent house can't say so itself.** So every five minutes it says "still here" to a watcher outside, such as healthchecks.io, which warns when it has heard nothing for 15. It says so only while the rules really run, and not when a driver broke or a text couldn't be delivered for a quarter of an hour. So the watcher also notices when the way to the phone is broken. Its own warning has to take another way to the phone than ours. The first "still here" comes after five minutes, or a service that starts again and again would sound healthy.

**Only calls out, always with TLS.** Nothing that they answer is read, apart from whether it worked, and no redirect is followed. The key and the watcher's address are in files of their own. Without `[warnings]` in the settings, warnings reach only the log. So the settings refuse a real lock then. `house test-warnings` tries both ways. Then look at the phone and at the watcher's own page: some watchers say yes to an address that they don't know.

Not there: a warning when a door sensor goes quiet that no lock depends on.

## Telling a screen-time app about a TV

A screen-time app counts a child's minutes while a TV is on. `[screen_time]` in the settings says where it is, which TVs it wants to hear about, and what it calls each. Then `crates/house/src/screen_time.rs` sends it `{"entityId": ID, "state": "on"}` or `"off"`. **So far the service has met only pretend TVs and a pretend app. A real TV needs its owner's yes.**

Give each `[[screen_time.tvs]]` a `name`, the app's `id` and one of these:

- `pretend_file` names a file that says `on` or `off`. Anything else is unknown.
- `google_tv` is the TV's IP address. Anyone at that address can answer.
- `apple_tv` is the TV's IP address. Add `keys_file` for the file that [pairing](tv.md#in-the-service) with `cargo run -p tv --example tv` makes. Only its owner may read it. **Whoever has it can press buttons on the TV.**

Each TV needs its own address, without a port. `house check` reads the key files without contacting a TV.

**The TVs are no devices.** They never reach the hub. So they aren't in the API or in Apple Home, and no caller can see or change them. The log names the TV when its state becomes known or unknown, or when the app refuses a report. It says why the reader can't tell, once each time the reason changes. It never says whether the TV is on or gives its address or keys. If the reader itself stops, the TV is unknown at once. A new reader starts a minute later.

**What is sent:** a change between on and off, at once, and the first state that is known after a start or a gap, even if it is the same as before.

- One request at a time for each TV, and only the newest state waits. A TV or an answer that is stuck holds up no other TV.
- After trouble it tries again until the app says yes: after a second, then with longer pauses, up to 30 seconds. When the app refuses the key, doesn't know the TV or has moved, somebody has to change something, and it tries every two minutes. A new state waits for the next try too.
- After a report arrived, the next one about the same TV waits for five seconds. So a TV that changes all the time sends a few, and always its last.
- A call that got no answer in ten seconds may still arrive, and then after a newer one. So a minute after the newest arrived, it is sent once more. An "on" that arrives even later than that would stay the app's last word until the TV changes again.

**When nobody has known a TV for a minute, the app is told "off",** unless that was the last thing that arrived. A shorter gap sends nothing. For the minutes that means:

- A TV without power stops them after about a minute. A TV that is on but can't be heard gives a child some free minutes. That is the smaller mistake of the two.
- An "on" that hasn't arrived when the state becomes unknown is dropped at once, because no minutes should start without knowing. An "off" still goes out.
- While this service is down, the app hears nothing, and an "on" from before goes on counting. After the start it gets the state as soon as that is known, or "off" after a minute.

**When nothing got through about a TV for ten minutes,** that is one [warning](#warnings-on-a-phone) for all TVs together. It is over when nothing waits any more.

The key and the address are as safe as those of the warnings: the key in a file that only its owner can read, TLS unless the app is on this computer, no redirect followed, and nothing that it answers is read apart from whether it worked.

## Who may do what

Each key needs `devices = "all"` or a list of device names. A name that doesn't exist stops the house from starting. A device left out of the list is as if it didn't exist, even for orders and pretend events. A caller with neither a key nor a list gets no devices, except that Apple Home gets those with a `homekit_id`.

On that list, `read` shows state, `control` changes fans, lights and plugs, and `pretend` lets a caller play the world around a pretend device. Without `lock` or `see_lock` the lock is hidden, and so are [a garage door and an alarm](#a-garage-door-and-an-alarm) without a right of their own. Unlocking also needs `unlock`, or `unlock_with_pin` for [a parent's PIN](#unlocking-with-a-parents-pin) each time. With `see_lock` a caller only sees the lock. `cameras_with_pin`, `wall_with_pin` and `family_with_pin` let a screen ask for a [pass](#passes) for that, and `check_passes` lets the agent ask whether one is good. None of these four has anything to do with a device. The settings hold only hashes of keys. The agent for the family's screens gets its own key with `read`, `control`, `lock` and `check_passes`. Neither the agent nor the screens ever get `unlock`. A screen gets rights with a PIN at most. `unlock`, a right with a PIN and `check_passes` never go together on one key, or the settings are refused.

The lock and its door sensor are separate. To a caller that sees both, the lock says which sensor is on its door: `"door":"driftwood-door"`. Whoever shows a door goes by that and never by the room, because there can be two doors in one (`examples/two-doors.toml`). A lock without it is one whose door isn't known. Two locks can't have the same sensor. Even without the sensor on its list, a caller that can lock still hears "the door is open" when that stops an order, and with `read` sees `needs_a_look` and whether the bolt may not hold the door.

`GET /changes` needs `read`. The first event, `all`, is the answer to `GET /devices`. Each `device` after that is one whole device, as in `GET /devices/NAME`, with its label and, if given, its room. The house sends `: still here` every 15 seconds. After 40 seconds without a line the screens must show everything as unknown.

Each caller has two places to listen, apart from ordinary requests. A third connection ends that caller's oldest one. The house ends a stream when the reader misses a change or the house can't pass another event to the writer for five seconds. In a quiet house the computer can keep taking messages long after the reader stops, so the house may take a long time to notice. A new connection always starts with `all`.

## Unlocking with a parent's PIN

`unlock_with_pin` is for a screen that anybody in the house can touch. The house itself checks the PIN, so neither the screen nor the agent can unlock without one. It is meant like this: the screen's own code sends the PIN straight to the house, with the screen's own key, and the agent never sees it. The house can't check that. And whoever takes over a screen can still note what a parent types there. The right needs `lock` and a key, and a caller can't have `unlock` too. [What is proved](#what-is-proved-about-the-pin) says when a PIN is looked at.

1. `POST /devices/NAME/ticket` gives `{"ticket": "…", "seconds": 30}`.
2. `PATCH /devices/NAME` with `{"state": "unlocked", "ticket": "…", "pin": "…"}` answers `{"wrong_tries": 0}` once the lock has done it. That number is how many PINs were wrong since the last right one, on all screens. With the right PIN it also comes with an error of the lock.

| `code` | Status | What it means |
|---|---|---|
| `wrong_pin` | 403 | With `tries_left` before the next pause, the house's or this screen's own. With 0 it has begun. |
| `paused` | 423 | Nobody looks at a PIN from this screen for so many `seconds`. |
| `ticket_gone` | 409 | The ticket was used, is too old, or was never good. Get a new one. |
| `busy` | 409 | Somebody has just typed a PIN on another screen. This one didn't count, and a ticket that was good still is. |
| `pins_off` | 409 | No PIN works right now. The log says why. |
| `pin_needed` | 403 | This caller can't do that without a PIN. |

For a lock that isn't on the caller's list, both answer what they answer for a device that doesn't exist, and nothing is counted. A PIN that isn't six digits is no try either.

**Everything about an unlock still holds.** The 4 seconds begin when the PIN comes in, and right after the service stood still, no PIN is looked at. A ticket's 30 seconds only have to last until the house has looked at the PIN: after that, only the 4 seconds count. Whoever hangs up before the house has looked has made a wrong try, and nothing unlocks. If nobody had begun to compare that PIN, nobody does any more.

**The newest order of a person wins,** and a PIN's place in that order is when it came in, not when the house was done looking at it. So when somebody locks the door in between, it stays locked, and the right PIN gets `replaced`. It still starts the counts over, and `wrong_tries` comes with it. An order to lock that is refused, because the door is open, cancels the PIN too: then type it again. Auto-lock isn't a person: when it locks in between, the PIN still unlocks. Whoever typed it stands at the door now, and had the look taken no time, their unlock would have come first and stopped auto-lock. After it, auto-lock begins its whole delay again.

**Two files** are named in `[pins]`. `file` holds the hash of each parent's PIN and the counts of wrong tries, belongs to one user alone, and is always replaced as a whole. Only one service can count in it. `secret_file` holds 32 random bytes that go into every hash. When one of them is missing, damaged, open to other users or doesn't fit the other, or `file` can't be written, nobody unlocks with a PIN, no [pass](#passes) is given or good, and everything else goes on. The log says why, and the service tries again every minute. `house check` says it too, except that it can't tell whether `file` can be written. With the wrong secret nobody even gets a ticket, so no right PIN counts as a wrong one. The same goes for a full disk, because the counts are saved once before each ticket (in a pause there are none, so nothing is saved for one). Only when the disk gets full after that does this one PIN count as wrong.

- `house new-pin-secret FILE` makes the secret, once, and never replaces one. Do this first.
- `house set-pin SETTINGS NAME` gives a parent a PIN, also while the service runs. It reads it from the terminal without showing it, or from the standard input. Each parent has their own, so the log can say whose it was. The first ones that somebody would try are refused, such as 123456, 121212 or a line on the pad. It can't know a birthday.
- `house forget-pin SETTINGS NAME` takes it away.
- When either has said that it is done, the PIN from before gives no order any more. One that it gave just before that can still turn the bolt, within its 4 seconds. Both wait for as long as another program keeps the file locked. The service gives up after 4 seconds.
- Neither starts a count over.

**Each screen's own count is in the file under its name in the settings,** because a change there can give it another number.

- A name that the file doesn't know starts with none. So a screen with a new name does too: only whoever can write the settings can do that, and they could do more. A new screen with an old name goes on with the old one's count.
- A screen that is gone from the settings, or has no right with a PIN any more, keeps its count in the file. So taking it out and putting it back wins nothing. Its pause stands still until it is back.
- Whoever has no wrong ones isn't in the file. It has room for 64 screens, those that are gone included. When there would be no room for a new one, nobody unlocks with a PIN, and the log says why. No count is ever dropped to make room, because its screen would start over once it is back.
- A file from before there were such counts is refused, and the log says so. Then delete it and set every PIN again.

**What a hash can't do:** it is Argon2id with 19 MB and two rounds, for each parent. But there are only a million PINs, so a hash alone would hold for hours. That is what the secret is for: whoever gets only `file`, such as from a backup, can't try a single PIN. Whoever gets both has them all within hours. So keep a copy of the secret, but not beside `file`. When it is lost, delete `file`, make a new secret, and set every PIN again.

**A copy that is put back** brings back the PINs and the counts of its day. So run `house forget-pin` again for everybody whose PIN was taken away since. The house doesn't prevent that, because whoever can write there can do more anyway: start the counts over, or give themselves `unlock` in the settings.

The log names the screen, what the PIN was for and the parent for a right one, and the first two for each wrong one, also when somebody hung up. It never has anything that somebody typed. No text goes to the phone about either: that would say who is home.

## A garage door and an alarm

**Both are only pretend devices so far.** They show how it will work. Any other kind is refused in the settings.

| | What is known | Orders | Rights |
|---|---|---|---|
| `garage` | `closed`, `open`, `moving` or `unknown` | `{"state": "open"}`, with a ticket and a parent's PIN | `see_garage` to see it, `open_garage_with_pin` to see and open it |
| `alarm` | `off`, `on`, `ringing` or `unknown` | `{"state": "on"}`, and `{"state": "off"}` with a ticket and a parent's PIN | `see_alarm` to see it, `set_alarm` to see it and give both orders |

- **No right opens a garage door or turns an alarm off without a PIN,** not even while it rings. It goes [the way of an unlock](#unlocking-with-a-parents-pin): the same two steps, codes, tries and pauses.
- **Nothing here closes a garage door.** Somebody may stand under it, so that needs a sensor of its own first. There is no such order, in the API or anywhere inside.
- **An alarm that rings isn't turned on again.** Nobody knows what each alarm would make of that, and it must not be a way to silence one without a PIN. The answer is 409 `ringing`, and nothing else changes: a parent's order to turn it off that waits for its driver goes on, and so does a PIN that the house is looking at. The answer is the same when it begins to ring before its driver takes an order to turn it on.
- **Only a person gives these orders.** No rule can name either, Apple Home doesn't show them, and they can't be on a Bond or a radio. The settings refuse all of that. Even with the right `pretend`, a caller can only close the garage door by hand and make the alarm ring.
- **Unknown is never "closed" or "off".** Both need `silent_after_minutes`. Without a report for that long, after a start or after a sleep, the state is `unknown`. It is also `unknown` from the moment when a driver takes an order until the device says something after that, however the order ends. So a garage door that opened and never said so isn't shown as closed.
- **Without a right to see it, it doesn't exist** for a key, in every route and in `GET /changes`.
- The key of a caller that takes PINs can't have `unlock` or `check_passes`. That goes for `set_alarm` too, so the agent's key can't turn an alarm on: the screen's own does.

**The newest order of a person wins,** and it is carried out within seconds or not at all, as for the lock. `rules::goal` is the smallest part of what [`bolt` promises](#what-is-proved-about-the-bolt) that this needs, and it is tested, not proved. There is one order at a time, and a newer one ends it. Its driver gets it once, within 4 seconds from when somebody asked. It is done when the device says so after that, and "not confirmed" after 20 seconds. After a sleep it is over. When somebody turns the alarm on while the house looks at a PIN that would turn it off, it stays on. The same goes when a driver is turning it off at that moment and nobody has heard since that it still rings: the order to turn it on goes out next. When the newest order is refused because the service stood still, an older one that no driver has taken yet is over too.

No text goes to the phone when an alarm rings or a garage door stays open. Each order with a PIN is in the log, and so is how it ended. Orders to turn an alarm on need no PIN, so somebody could give very many. They don't take the room in the log that is kept for the lock, and when the same line comes again and again, it is left out for a while.

## Passes

Some things at a shared screen are only for parents and aren't a device: seeing the cameras inside, changing what the wall shows, and what parents decide for the family. The house has none of these. It checks the PIN and gives the screen a pass, the screen gives that to the agent, and the agent asks the house whether it is good.

| Purpose | The screen's right | How long a pass is good |
|---|---|---|
| `cameras` | `cameras_with_pin` | Five minutes |
| `wall` | `wall_with_pin` | Until nobody has asked about it for two minutes, and fifteen minutes at most |
| `family` | `family_with_pin` | One minute, and the first good answer uses it up |

1. The screen: `POST /passes/PURPOSE/ticket` gives `{"ticket": "…", "seconds": 30}`.
2. The screen: `POST /passes/PURPOSE` with `{"ticket": "…", "pin": "…"}` gives `{"pass": "…", "seconds": 300, "wrong_tries": 0}`. The seconds are how long it is good when nobody asks about it.
3. The agent, with `check_passes`: `POST /passes/PURPOSE/check` with `{"pass": "…", "screen": "hall-screen"}`, the name of the screen that shows it, answers `{"seconds": 287}` when it is good. For `family` that is 0 seconds: it was good for this one thing. Whose PIN it was isn't in the answer.
4. The screen: `DELETE /passes/PURPOSE` gives its pass back early. That is 204, also when it has none.

**A pass that isn't good** is 409 `pass_gone`, whether it is wrong, too old, used up, for another purpose or another screen's. Then nothing happens to any pass: none is used up, and none lasts longer. The other codes are those of [an unlock](#unlocking-with-a-parents-pin). Whoever lacks the right, or names another purpose, gets the answer of a route that doesn't exist, whatever they send, and nothing is counted.

**It goes the way of an unlock,** with the same tickets, tries and pauses, those of doors included: there is one guard for everything. A screen has one ticket at a time, so a new one for whatever ends the one before. A ticket for one thing with a PIN for another is `ticket_gone`, and that isn't a try. A screen for passes needs no `lock` and no device on its list. It counts as one of the 16 callers that may have rights with a PIN.

**What ends a pass early:**

- A new one for the same screen and purpose. So a screen has three at most.
- A restart, a sleep, or a clock that was set. Passes are only in memory, and only as hashes. A sleep of up to two seconds isn't noticed, and neither is a clock that was set by as little.
- `house forget-pin` or `house set-pin` for the parent whose PIN gave it, even when the PIN is the same again. When either has said that it is done, no check says "good" any more.

A pause doesn't end a pass that is there already.

While the files in `[pins]` aren't right, a check answers `pins_off`, because nobody can tell whose PINs are still good. The log says so once, and not for each check. Only four checks wait for the file at a time. Any more are `busy` at once, so that a file that somebody keeps locked takes no connection away from an order to lock.

**What the agent has to do:**

- Ask again each time, and not go by an older answer: the seconds are the most that is left, not a promise.
- Ask about one for `wall` only when somebody changes something. Each good answer keeps it alive for two more minutes, so asking on a timer would keep it for the whole fifteen.
- Take every answer but a good one for a no. `busy` says nothing about the pass, though: more than four checks came at the same time. So show nothing, and ask again shortly. When the answer about one for `family` gets lost, that pass is used up all the same.
- Know for sure which screen shows the pass. The house compares the name that the agent sends, and can't check that it is true.

**What the screen has to do:** when somebody closes the pad while a PIN is on its way, hang up that request first, and only then give the pass back. Otherwise a new one can still come after that.

## Apple Home

We speak HomeKit's own protocol, with our own small server in Rust. [homekit.md](homekit.md) has the comparison, the numbers and what isn't proven yet.

Apple Home has no word for a door that nobody hears from. Whoever asks gets an error. Who only listens is told that the sensor doesn't work, and the same goes for a leak sensor. Whether the Home app shows that, we don't know yet: it may keep showing the last known state until it asks again. For the bolt there is a word, and it is sent. With each unlock the bolt is unknown for a moment, too. While an order from Apple Home is on its way, whoever asks hears that word as well, and no error, and where the order wants the bolt. A bolt that [may not hold the door](#the-rules) is "unlocked" there, so a tap asks to lock, and that is refused. To pull the bolt back in, turn it by hand or use the API.

## The cloud: only warnings and screen time

Lights and the lock never depend on it. These rules hold for whatever goes there:

- The house only calls out. Nothing in the cloud can command the house, and no answer from it is ever read as an order.
- Nothing that shows who is home or when. That includes the state of doors, lights and the lock, and their history. This rule stands. A [screen-time app](#telling-a-screen-time-app-about-a-tv) gets reports about a TV, which do show when somebody is there, only when the owner of the house has decided so, by putting it in the settings.

Only [warnings](#warnings-on-a-phone), "still here" and those reports go out, and only when the settings say where. A status page or history isn't worth it: it would show when people are home.

## Before a real house

In this order, each with the owner's yes:

1. A real iPhone and home hub with pretend devices, and the announcement on the network.
2. A backup of the HomeKit state file, and a tested restore. Without it the whole home has to be set up again.
3. Fans or lights only, for a few weeks, beside whatever runs them now, with a real Bond. Each thing moves only when it has proven itself here, and the old way keeps running until then.
4. The lock last, after an independent review of the pairing code, those weeks without surprises, and the list below.

What the lock still needs:

- **An independent look at [what is proved](#what-is-proved-about-the-bolt),** above all at whether the promises are the right ones.
- **Drivers that keep their side.** What a lock's driver says after it took an order counts as the answer. So it finishes one movement before it takes the next order, and says nothing about the bolt while it moves. Then it always says where the bolt is, even if that is nothing new, with the hub's time and not the lock's own. Otherwise somebody hears "jammed" about an old jam, or "not confirmed" about a door that did open.
- **Door reports that are new, and come when they are needed.** An old "open" that keeps coming back would hold auto-lock off for good, and somebody hears of it only after the time in the settings. And after a sleep, or a clock that was set, the hub has to be able to ask: until the sensor speaks again, the door is unknown, and a person can lock it while it is open.
- **A door sensor on a radio that is never wrongly "closed".** The settings refuse one until these are solved:
  - Zigbee2MQTT sends its last "closed" along with a new time when the sensor says something about its battery. `filtered_cache: [contact]` stops that, and we can't see whether it is set.
  - When the radio program's clock is ahead, an old "closed" looks newer by as much, and we notice only what comes from the future.
  - When the clocks were set back and then the connection is a new one, an old "closed" can look new once the clock passes its time again.
  - When the radio program freezes or loses its stick, "closed" stays known for up to a minute and a half. If the door opens while the stick is gone for less than a minute, nobody ever says so.
- **Two door reports with the same time.** The last to arrive wins, so "closed" can beat an "open" that is really newer. A driver that passes on a device's own rough times would need "open" to win.
- **An alert at once when auto-lock's bolt goes out while the door opens.** For a person's order there is one. For auto-lock's it takes the time in the settings.
- **An encrypted way to the lock that only this service uses.** Today's way to the radios sends the broker's password in the clear, and the settings refuse a lock there.
- **Nothing on the way that keeps an unlock.** Whatever carries it out has to do that within seconds or not at all: the driver, a radio program, and the lock's own radio. What a driver has taken, the hub can't take back.
- **Fewer tries on a screen that parents use.** There, each right PIN, whatever it is for, makes [the pauses short again](#what-is-proved-about-the-pin). Whether it should take back less than that, or a parent should have to look at the wrong ones first, isn't decided.
- **A silent door sensor that people can see in Apple Home**, and HomeKit apart from the rules. See [homekit.md](homekit.md).

What a garage door and an alarm need, on top of what the lock's driver does:

- **An order that only opens.** Many openers have one button for both ways. An opener like that could close the door on somebody, so it can't be used.
- **A sensor on the door** that says whether it is closed, and one that sees whether somebody stands under it, before anything here may close it.
- **More time.** A real door can take longer than the 20 seconds after which an order is "not confirmed".
- **An alarm that never falls silent when it is told to be on.** The house doesn't send that to one that is known to ring. But it can begin to ring while the order is on its way. And when a driver took an order to turn it off, after a right PIN, and the alarm never answered, its state is unknown. Then an order to turn it on does go out, although it may still ring.
- **An alarm that is quick to go off.** An order to turn it on that waits behind a slow one to turn it off is over after 4 seconds. The same happens when the alarm says once more that it rings in between. Then it ends off, although the newest order was to turn it on. Whoever asked hears that it failed.
- **Somebody who hears of it:** a warning on the phone when it rings, and when it was quiet for too long.
