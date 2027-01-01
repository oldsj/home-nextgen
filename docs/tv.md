# Whether a TV is on

`crates/tv` connects to one Apple TV or Google TV and says whether it is on, off, or not known, and since when. A screen-time app counts a child's minutes while a TV is on. When nobody tells it that the TV went off, they run on.

**The service uses it for [screen time](design.md#telling-a-screen-time-app-about-a-tv). So far it has met only pretend TVs.** Each step with a real TV needs its owner's yes.

**"Since"** is when we first said so. After a gap, the TV may have gone off long before. For "not known" it is when the TV last said how it was, so whoever counts minutes can see from when on nobody knew. If the TV has never said anything, it is when we began to watch.

## In the service

In `[screen_time]`, set `send_to` and the app's `key_file`. Give each `[[screen_time.tvs]]` a `name` and the `id` the app uses. Choose one way to read it:

- `pretend_file = "data/lagoon-tv"` for a file that says `on` or `off`.
- `google_tv = "192.0.2.21"` for Google Cast.
- `apple_tv = "192.0.2.20"` together with `keys_file = "data/lagoon-keys"` for Apple TV.

Give each TV its own fixed IP address. Leave out the port. File names count from the folder of the settings file.

For Apple TV, pair once with `cargo run -p tv --example tv -- pair ADDRESS KEYS`. It asks for the code on the TV and creates the file `KEYS`. For a real TV, [read the steps first](#what-only-a-real-tv-can-show). Only with the owner's yes, add `--real-tv-and-its-owner-said-yes` at the end. **Whoever has that file can press buttons on the TV.** Keep it readable only by its owner (`chmod 600`). The service checks the file at startup and with `house check`. It never pairs or sends orders.

If the log says the TV has forgotten us, pair again and give the service the new file. If it says another device is there, check the address first.

## Google TV

`tv::cast::Watch` asks Google Cast on the TV, at one address on TCP port 8009. It needs no pairing. It sends only a greeting (`CONNECT`), a question (`GET_STATUS`) and the two messages that show both sides are still there (`PING` and `PONG`).

**Anyone on the same network can pretend to be the TV.** TLS 1.2 or 1.3 encrypts the connection. The TV signs its own certificate, so we have no way to check who it is. We go by the address alone and send nothing secret.

| What the receiver says | We say |
|---|---|
| `isStandBy` is false | On |
| `isStandBy` is true | Off |
| The field is missing, the answer makes no sense or the connection ends | Not known |

The TV can send a change by itself. We believe it at once and ask again within a second. An answer to an earlier question can't undo the change. We also ask every 30 seconds while it is on or unknown, and every 5 minutes while it sleeps.

Every 5 seconds we send a ping. After three unanswered pings or three unanswered questions, the TV is unknown. A pong alone tells us nothing about power. We try again after 5 seconds, then 10, 20 and so on up to 5 minutes. After half an hour on one connection the pauses start over.

**What only a real Google TV can show.** Does it say it is in standby when the screen goes dark? Does it leave the field out, or go silent? Does asking wake it or keep it awake? Try the idle screen and another input too. Each step needs the owner's yes.

For that trial, `cargo run -p tv --example cast -- ADDRESS --real-tv-and-its-owner-said-yes` prints changes. Without that flag it takes only `127.0.0.1:PORT`. The summary gives `isStandBy`, `isActiveInput`, whether an app runs and whether it is the idle screen. It leaves out app names, IDs and what is playing. Only `isStandBy` decides. No app doesn't mean off: an app that somebody starts on the TV itself may not be in the answer.

`cargo test -p tv` includes a pretend Google TV, silence and a lost connection. `experiments/tv/check-cast.sh` runs our reader against a receiver built with castv2 and PyChromecast against our pretend TV. Only the build needs a network.

## Apple TV

**It gives a TV no orders:** there is no code for a button, for sleep, wake or apps. What it does send:

- **Pairing, once,** when somebody starts it. The TV shows a code, and has one more device in its list afterwards.
- **On every connection,** the question about the port, and the messages with which both sides show who they are.
- **After that, only five messages.** They are in a list in `crates/tv/src/session.rs`, and a test compares what a TV hears with it.

Whether a connection or a question alone can light up the screen of a sleeping TV [isn't known yet](#what-only-a-real-tv-can-show).

### How it knows

It speaks Companion, the protocol of Apple's own remote. Apple doesn't document it. What we know comes from the source, the documentation and the bug reports of [pyatv](https://pyatv.dev) 0.18.0, which has years of use with real Apple TVs.

- **The TV says so by itself** when it falls asleep or wakes up. That is known at once.
- **We ask too,** a second after its news, every 30 seconds while it is on, and every 5 minutes while it sleeps. News can fail to come: somebody's TV with AirPlay speakers [didn't tell](https://github.com/postlund/pyatv/issues/2209) that it was asleep, but said so when asked. And a connection can [stay open with nobody answering](https://github.com/postlund/pyatv/issues/2845).
- **Without an answer in 5 seconds nothing is known.** Then it connects again, after 5 seconds, 10, 20 and so on up to 5 minutes. The pauses start again from 5 seconds only after a connection that lasted 30 minutes. So a sleeping TV that keeps hanging up soon is left alone for 5 minutes each time, and one that does it after half an hour gets two connections an hour. The price: a TV that is on, but often loses its connection, is "not known" for up to 5 minutes each time.

So when a TV goes off without a word, that is known after about 30 seconds. **When it wakes up without a word, it can take 5 minutes.**

**When an answer contradicts the news,** the news counts at first, because it tells of a change and the answer may lag behind. It asks again after 2 more seconds, and after another 4. When the third answer still says something else, the answer counts, and the next question comes after 30 seconds, for "off" too. For a child's minutes both mistakes are bad: with a wrong "on" they run on, and with a wrong "off" they stop while the child watches. This way, news that was wrong counts until the third answer. That is about 7 seconds when the TV answers at once, and up to 26 when each answer takes nearly the 5 seconds that it may. An answer that is wrong even then counts until the next one, for 30 to 35 seconds. Nobody knows yet whether a real TV ever does either.

- **The same wrong news again** doesn't start all this again. After the third answer it is only a reason to ask, within 8 seconds or so. If the TV really wakes up then, "on" comes that much later.
- **News with a state that we don't know** is "not known" only until the first clear answer.

**Which TVs.** The state was first seen with tvOS 16.5. People report it with 26.5, 26.6, 27.2 and 27.3. Newer ones answer only after a second greeting, and tell their news only to somebody with an ID of its own. We send both.

**Why not the other way.** AirPlay can be asked too. It works out "on" from the speakers that are connected, so with a HomePod a TV that sleeps still looks on. It also needs a connection that seems to [wake a sleeping TV](https://github.com/home-assistant/core/issues/184074) again and again.

### What on and off mean

| The TV says | We say | Why |
|---|---|---|
| Awake | On | |
| Screen saver | On | The picture is still there, and one press goes on with the film. The TV falls asleep by itself later |
| Idle | On | It isn't "asleep", which has a word of its own. Nobody has seen a TV say it yet |
| Asleep | Off | Also while it plays music on a HomePod: there is nothing to watch |
| Anything else, or nothing | Not known, with the reason | A lost connection is never "off" |

**It is about the Apple TV, not the screen.** When somebody switches the screen off, or to another input, and the Apple TV stays awake, it is still "on". Many screens send an Apple TV to sleep when they go off (HDMI-CEC), but not all do.

### Who is who

- Somebody pairs once, with the four digits that the TV shows. After a wrong one it starts again, with a new code.
- After that, both sides show who they are on every connection, and everything is encrypted. The TV has to go first. Another device at the same address is refused, and learns nothing about us.
- **The keys can do more than this program.** Whoever has them can also press buttons on that TV, with another program. So they belong in a file that only its owner can read. The program never logs them, and wipes them from memory after use. To end a pairing, remove it in the TV's settings.
- When the TV says that it doesn't know us, somebody has to pair again. That counts only after it has shown who it is. Somebody who can change what goes over the network can still make us believe it, but gets nothing for it: pairing needs the code on the TV.
- The port changes, so before each connection the TV's address, and nobody else, gets one DNS question. A forged answer can only lead to another port, where the TV would have to be.

### What is proven

- `cargo test -p tv`: pairing, a wrong code, another TV, messages that were changed, repeated or cut, and the official test numbers for SRP. Also a TV that can't be reached, that hangs up, says nothing, refuses, has forgotten us or contradicts itself.
- `experiments/tv/check.sh`: our client with the pretend TV of pyatv's own tests, and pyatv with ours, in a container without a network. Run it after every change to `crates/tv`.
- The format of the messages was also compared with Apple's own reader and writer on a Mac, by hand.

All of them could share a mistake about what a real TV does. Only a real one can show that.

### What only a real TV can show

In this order. `cargo run -p tv --example tv` does it all, without the service. It connects only to a port on this computer, unless its line ends with `--real-tv-and-its-owner-said-yes`. **Each step on a real TV needs the owner's yes.**

Before the first one, the owner gives the TV a fixed address in the router. In the TV's settings, under AirPlay and HomeKit, "Allow Access" has to be "Anyone on the Same Network", or it can't be paired. That also opens AirPlay to everybody on the home network. Whether it can be set back after pairing is one of the things to find out.

| | To find out | Needs |
|---|---|---|
| 1 | Does it answer the question about its port, and show a code? Does the pairing work? At the end we check the TV's signature, and that check hasn't met a real TV yet | Somebody in front of the TV, 5 minutes |
| 2 | Is it "on" while it is on? Put to sleep with its remote, is it "off" within a second or two, and "on" again after waking? | The same person, 5 minutes |
| 3 | **Does the screen stay dark** when the program connects to a sleeping TV, and when it asks? If not, stop here | Somebody who watches the screen for 10 minutes |
| 4 | **Does it still fall asleep by itself** while the program asks every 30 seconds? Look up "Sleep After" in its settings, and leave it alone for longer than that, first without the program and then with it. If only the program keeps it awake, stop here: a child's minutes would run on, and it has to ask less often | Two times as long as "Sleep After" says, while nobody uses the TV |
| 5 | Does the connection last a whole night, or how often does it end? Is the first "on" in the morning on time? | A night, nobody |
| 6 | With a HomePod or an AirPlay speaker for the sound: does it say "off"? pyatv's author saw a TV that stayed awake then | Only if the home has one |
| 7 | Somebody switches off the screen with its own remote, or takes another input. Does the Apple TV fall asleep? | 5 minutes at each TV |
| 8 | After a restart of the TV, a power cut, and an update of tvOS: does it come back by itself? | Waiting for one |
| 9 | Next to the program that does it today: are the times the same? Does one cut off the other? With several programs on one TV, [connections that end every few seconds](https://github.com/postlund/pyatv/issues/2928) are reported | A few weeks, nobody |

Each other TV starts at 1 again. When a TV stays unknown for a minute, [the service tells the app "off"](design.md#telling-a-screen-time-app-about-a-tv).
