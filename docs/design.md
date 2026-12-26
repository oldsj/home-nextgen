# Design

A small service that runs the parts of a home that must always work: lights, fans, plugs, a door lock, and the few rules they follow. People use it through Apple Home.

**Today it only knows pretend devices, in a made-up house (`examples/tide-cottage.toml`).** It listens on its own computer and announces nothing.

## What it must do

- Work when the internet, the cloud and every other computer in the house are off.
- Never guess. What isn't known is shown as unknown, and no rule acts on it.
- Be small enough for a computer with 1 GB of memory, and for one person to look after.

TVs, cameras, thermostats and calendars are out of scope.

## The parts

| | Knows about | Doesn't know about |
|---|---|---|
| `crates/rules` | Devices, the rules, who may do what | Clocks, files, networks, HomeKit |
| `crates/homekit` | Apple's protocol: pairing, encryption, accessories | This house, its rules |
| `crates/house` | Everything else: state, time, drivers, the HTTP API, the settings file | How HomeKit's encryption works |

All reports, orders and ticks go through one place, the hub in `crates/house`, one at a time. The HTTP API and Apple Home both use the hub as a named caller, so neither has a way around the permissions.

Drivers for real devices don't exist yet. They would sit where the pretend ones do.

## The rules

**Morning fans.** At a set local time, turn off the listed fans that are on. Each fan is looked at once a day, within ten minutes of that time. After that the day is skipped, because by then someone may want the fan on.

**Auto-lock.** Lock the door when, for the whole delay and without a break, the door was known to be closed and the bolt was known to be unlocked. What follows from that:

- An open or unknown door means no order, and stops one on its way. A sensor that is silent for too long is unknown.
- After a restart nothing is known, and the delay starts again. So it does after a gap in the reports, a clock that jumps, or a person's order.
- After three orders in a row that didn't lock, or a jam, it stops and raises an alert.
- No rule can unlock. Only a caller with that permission can make such an order.

**People.** Someone may lock while the door is unknown, so that a dead sensor battery can't stop them locking up at night. They can't lock while the door is known to be open. Unlocking is never refused because of the door. Apple Home doesn't say whether a person or one of its own automations asked, so it always counts as a person.

A bolt that is already moving can't be called back. If the door opens in that second, the bolt comes out anyway.

## Who may do what

Each caller has its own key and its own list: read, control, lock, unlock. Nothing is allowed by default, and unlocking is never part of something else. For a caller without `lock`, the lock doesn't exist. The settings file holds only hashes of keys.

## Apple Home

We speak HomeKit's own protocol, with our own small server in Rust. [homekit.md](homekit.md) has the comparison, the numbers and what isn't proven yet.

Apple Home has no word for a door that nobody hears from. Whoever asks gets an error, but nothing can be sent to who only listens, so there the last known state stays until it asks again. For the bolt there is a word, and it is sent.

## The cloud: nothing for now

Lights and the lock never depend on it. If something goes there later, these rules hold:

- The house only calls out. Nothing in the cloud can command the house, and no answer from it is ever read as an order.
- Nothing that shows who is home or when. That includes the state of doors, lights and the lock, and their history.

One thing would be worth it: **an alert when the house goes quiet**, because a service that has stopped can't say so itself. The house would send "still here" every few minutes, and a small Cloudflare Worker would send a message when that stops. A status page or history isn't worth it: it would show when people are home.

## Before a real house

In this order, each with the owner's yes:

1. Fans or lights only, for a few weeks, beside whatever runs them now. Real drivers, a real iPhone and home hub, and the announcement on the network.
2. A backup of the HomeKit state file, and a tested restore. Without it the whole home has to be set up again.
3. The lock last, after an independent review of the pairing code, those weeks without surprises, and the list below.

What the lock still needs:

- **Its answers have to belong to the right order.** What it says counts from the moment an order is given, not from the moment its driver takes it. So if one movement jams, the next person's order ends as "jammed" too, without having been tried.
- **Two door reports with the same time.** The last to arrive wins, so "closed" can beat an "open" that is really newer. A driver that passes on a device's own rough times would need "open" to win.
- **An alert when the bolt goes out while the door opens.** The person who gave the order hears about it, but nobody else does.
- **A silent door sensor in Apple Home**, and whether a problem with HomeKit may stop the whole service at the start. See [homekit.md](homekit.md).
