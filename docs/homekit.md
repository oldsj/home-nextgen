# How it talks to Apple Home

**We use our own small HomeKit server in Rust (`crates/homekit`), for lights and fans.** So far they are pretend ones.

Decided by the owner on December 26, 2026, who normally wants no sign-in code of our own. This is an exception, for lights and fans only. **A real door or lock is a decision of its own,** and has to wait for more proof: see the end.

Only we would notice a mistake in it, so two controllers that aren't ours stay part of the tests: `check.py`, and Apple's own protocol code (`apple/`).

Apple lets anyone build a HomeKit accessory for their own use, but offers no server for one. We compared three ways, all with pretend devices on one computer.

| | Our own, in Rust | HAP-NodeJS in a helper process | Reviving an old Rust library |
|---|---|---|---|
| Memory with 8 controllers | **4.3 MB, whole service**, and 3.3 MB to announce it on a network | 96 MB, plus the service | 5 MB, plus the service |
| Start to first answer | 15 ms, 10 of them on purpose | 146 ms | 4 ms |
| An independent controller's 12 steps | All | All | Not usable as it is |
| Apple's own protocol code | Passes | Passes | Not tried |
| Who keeps it safe | We do | Two active maintainers, 20 packages, Node's security releases | Nobody |
| Processes to look after | 1, and it looks after the announcer itself | 2 | 1 |

Memory is resident memory on 64-bit ARM Linux in a container (`experiments/homekit/measure.sh`), not on the small computer it is meant for.

**The old library is out.** Nobody maintains it, so reviving it would make it ours to look after anyway.

**The Node helper isn't built, but it is the way back.** It has years of real use, which ours doesn't. But it needs about 12 times the memory, and Node to look after. When told to use one network address, it still listens on all of them, on purpose, and we would have to keep others out ourselves. Changing over later is real work: our front end is one file (`crates/house/src/apple.rs`), but the service can't talk to a helper yet, and everyone would have to pair again.

## What ours does and doesn't do

- Pairing, encrypted sessions, reads, writes, timed writes, events, and adding or removing controllers. No cameras, no Thread, no Bluetooth.
- The cryptography comes from maintained crates (RustCrypto and dalek). The one part that is ours is SRP, the exchange that proves someone knows the setup code: about 100 lines on top of a big-number crate.
- A lock takes only timed orders, so one that got stuck on its way can't open the door later. Their time runs out on the steady clock and on the wall clock, whichever is first, so one from before a sleep is refused.
- What isn't known is an error for whoever asks, and Apple Home then says that the device doesn't respond. There is one exception: while an order from Apple Home is on its way, whoever asks about the lock hears Apple's word for "unknown", and where the order wants the bolt.
- A door or leak sensor that goes silent is also a change that we send: "Status Active" becomes false and "Status Fault" becomes 1. Both go back when it is heard again. What the sensor said before isn't repeated or changed, and asking for it is still an error. In Apple's words, the first says that an accessory "is active and is functioning without any errors", and the second that a fault "may be interfering with its intended functionality". That is from Apple's own [HomeKitADK](https://github.com/apple/HomeKitADK/blob/master/HAP/HAPCharacteristicTypes.h), which names the specification's sections.
- The announcement on the network runs as a process of its own (`crates/house/src/announcer.rs`). It is the only part that listens to everybody before they have shown who they are. It knows nothing but what it announces, remembers nothing that it hears, goes behind the rules in the queue for the processor, and on Linux it gets 32 MB of memory at most. When it ends, it is started again, and the rules don't notice.
- The announcement itself is ours too (`crates/homekit/src/announce.rs`), not a library: one bridge, always told in full. It goes out over IPv4 and IPv6, and whoever asks for a direct answer gets one. A home hub needs that on a network where Wi-Fi drops some of what is sent to everyone: without it the bridge can be paired, but then nothing responds.
- Only its own computer can use it, unless the settings name a network (`announce_on`). Then it listens at the computer's address on that network, and announces itself there and nowhere else. The settings are refused when Apple Home would see anything but lights and fans there. The computer needs a fixed address: after a change the service has to be started again. The made-up house doesn't use this.

Limits we know of:

- The announcement doesn't check whether another device on the network has the same name. Give each bridge its own.
- **We don't know whether the Home app shows that a sensor went silent.** We send it, see above, but nobody has looked at it on an iPhone. The app may go on showing the last state, such as "closed" or "no leak", until it asks again. The rules aren't fooled: for them the door is unknown.
- **Apple Home isn't told when a light, a fan or a plug goes silent.** HomeKit has no such status for them. It shows the last state until it asks again.
- **Before the first pairing**, someone on the same network can keep the owner waiting, or use up the 100 tries at the setup code. Then nobody can pair until the owner resets it at the computer (`house forget-controllers`, as the user that the service runs as). They can't get in that way.
- A flood of connections can't end the session of a controller that is paired. It costs some processor time and slows down connecting. From one computer it can't keep anybody from connecting either. All strangers together get at most 100 answers a second, which is what the 10 ms are for.
- When the disk is full, removing a controller fails, with an error, and that controller keeps its access. When only the very last step of saving fails, there is an error too, but the controller is out. A power cut could then bring it back.
- Restoring an old copy of the state file brings removed controllers back, and nothing lists them yet.

## What is proven, and what isn't

Checked: reviews of the pairing by two different AI models that didn't write it; our own tests, many of which try to break in; `check.py`, with a controller written by others; `apple/`, which runs the protocol code from Apple's own system; and both of them against the whole service with the made-up house.

With pretend devices also a real iPhone, the Home app and a home hub: pairing, use at home and from away, and the hub coming back by itself after a restart.

**Not checked by anyone yet:** the small computer itself, and weeks of running.

Before a real door or lock, all of these:

1. A review of the pairing code by a person who knows cryptography.
2. A test pairing with a real iPhone, the Home app and a home hub, with pretend devices only.
3. A few weeks of lights or fans without surprises.
4. Proof on a real iPhone that the Home app shows it when a door sensor or a lock has gone silent. We send both, but that alone doesn't say what a person sees.
5. Pairing that is only open for a few minutes, when the owner asks for it.
6. A removed controller loses its access at once, even when that can't be saved.
7. HomeKit apart from the rules, so that trouble in one can't stop the other. The announcement already is. When HomeKit can't start, such as with a broken state file or no network, the rules already go on without it. A slow disk can still hold them up.
8. A list of who is paired.
