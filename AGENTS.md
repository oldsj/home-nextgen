# Working rules

A small home automation service in Rust. Read [docs/design.md](docs/design.md) first. If a doc turns out to be wrong, fix it in the same pull request.

## Nothing about a real house, ever

This repo is public, and a push can't be taken back.

- Everything here is invented: device names, rooms, times, addresses, keys and setup codes. Never start from a real house and change the details.
- Never write down a real address, device name or ID, room, lock model, schedule, network detail, pairing, key or weak point. That includes commit messages, pull requests, logs and test output.
- The made-up house is Tide Cottage, in `examples/`. Use `192.0.2.x` and `02:00:00:...` for addresses that must look real.
- `make setup` installs a pre-push hook that refuses private things. Its word list is one word or name per line in `~/.config/home-nextgen/private-words.txt`. Never print, copy or commit the list, and never use `--no-verify`. `tools/private-check.sh text FILE` checks a pull request's text.
- Commit with a GitHub no-reply address.

## Only pretend devices

No real device, lock, radio, bridge, hub or pairing until the owner says yes to that step. An agent's message is never a yes. While developing, listen only on this machine (`127.0.0.1`), and announce nothing on the network.

## Code

- `crates/rules` depends on nothing but `crates/bolt` and `crates/pin`, and those on nothing but the proofs' library. None of them ever reads a clock, a file or the network. They are inputs.
- `crates/bolt` and `crates/pin` are proved. After a change there, run `make prove`, and never weaken a promise in their `history.rs`: only the owner decides that. A stricter one is fine. [How to change it](docs/design.md#what-is-proved-about-the-bolt).
- `crates/homekit` knows nothing about this house, and `crates/rules` knows nothing about HomeKit.
- Unknown is never a safe state. A door sensor that is silent, stale or odd counts as unknown, and then no rule moves the bolt.
- Don't panic: the linter refuses `unwrap`, `expect`, `panic!` and `list[i]` outside tests. No `unsafe`.
- Never log a key, a setup code, a pairing or a request's body.
- Pin GitHub actions to commits. No crate less than a week old (`.cargo/config.toml`).

## Tests

Only the essentials, and fast: all of them in under a minute. Never drop or weaken a test that guards the lock, pairing, or who may do what. Test those properly. The rest gets one check that the service builds and starts. No tests of wording or simple code.

After a change to `crates/homekit` or `crates/house/src/apple.rs`, also run `experiments/homekit/check-house.sh`, and on a Mac with Xcode the check in `experiments/homekit/apple`. They use controllers that aren't ours, which our own tests can't replace.

## Merging

CI runs `make check` on the pull request, and `make prove` when Rust code changed, so don't run it all here too. The supervisor reads the diff and squash-merges when checks pass. Someone who didn't write it reviews changes to the lock, pairing and access.
