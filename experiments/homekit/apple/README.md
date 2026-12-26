# Apple's HomeKit code against a pretend bridge

This runs the code Apple's home daemon speaks HomeKit with (`CoreHAP`, a private framework) against a bridge on `127.0.0.1`. It pairs, lists, reads, writes, subscribes, waits for an event, sees a restart through, and unpairs. It takes about 10 seconds.

It touches no real home. The code comes from the iOS simulator's files. The simulator is never started, no home daemon runs, no Apple account is needed, and nothing is searched for or announced on the network.

## Run it

You need a Mac with Xcode, its iOS simulator runtime, and Node.js.

```sh
npm ci --ignore-scripts
node check.mjs 51997 101-48-005                                            # the bridge in bridge.mjs
node check.mjs 51997 101-48-005 -- path/to/bridge 51997 path/to/state      # any other bridge
```

It prints one JSON line per step, and exits with 0 when all of them worked. `WIRE=1` adds each request and answer, but never what pairing exchanges.

Another bridge must:

- listen on `127.0.0.1` at that port, with that setup code, and start out unpaired;
- have a light, a contact sensor and a lock;
- print its TXT record as one line at the start, such as `TXT {"id":"02:00:00:00:00:02","c#":1,"sf":1,"ci":2,"ff":0,"md":"Pretend","pv":"1.1","s#":1}`;
- keep its pairings when it is stopped (SIGTERM) and started again;
- send an event within 15 seconds of an attempt to unlock, from the lock's current state or the contact.

Both kinds of unlock are only reported, because a lock may refuse them.

## What it doesn't cover

- **The Home app and the `HomeKit` framework.** Without an Apple account, `HMHomeManager.addHome` fails with `HMErrorDomain 2040`, and the daemon logs "No iCloud account. Creating home is not allowed." (iOS 27.3).
- **Finding the bridge (Bonjour).** The script hands Apple's code the TXT record and the address.
- **What the daemon adds on top**, such as when it reconnects and what it subscribes to.

`CoreHAP` is private, so an Xcode update may break `client.m`.

## What Apple's code does

Seen with iOS 27.3. A HomeKit server has to cope with all of it.

- After a wrong setup code it starts again from the first step, on the same connection.
- It pairs on one connection, and opens a new one for pair-verify and the encrypted requests.
- After a restart it connects again at the next request, runs pair-verify, and reads all of `/accessories` before that request.
- It doesn't subscribe again by itself after a restart. Subscriptions end with the connection.
- If a characteristic has the `tw` permission, it turns a plain write into a timed one (`/prepare`, then the write).
- A timed write's `pid` is a random unsigned 64-bit number, often too big for a signed one or for a JavaScript number.
- It writes a switch as `true`, and accepts `0`, `1`, `true` or `false` when it reads one.
- It accepts answers with a `Content-Length` and chunked ones.
- A refused write must be a `207` with a status for each characteristic. It reports `-70402` as "not reachable", `-70403` as "busy", `-70408` as "internal timeout" and `-70412` as "not supported".
