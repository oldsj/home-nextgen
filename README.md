# home-nextgen

A small home automation service in Rust: lights, fans, plugs and a door lock, the few rules they follow, and Apple Home. "home-nextgen" is a working title.

**It is an experiment, and there is nothing to install.** It only knows pretend devices in a made-up house. Don't connect it to a real lock.

| Folder | What it holds |
|---|---|
| `crates/rules` | What the house decides, in plain Rust: no clock, no network, no HomeKit |
| `crates/homekit` | A small HomeKit accessory server |
| `crates/house` | The service that puts them together |
| `docs/` | [The design](docs/design.md) |

## Build

You need [rustup](https://rustup.rs), which fetches the right Rust by itself.

```sh
make setup   # once per clone: the hook that keeps private things out
make check
```

## Security

Please report a problem privately: open this repo's **Security** tab, then **Report a vulnerability**. One person maintains this in spare time, so there is no promised response time and no bounty.

## License

Source-available under the [Business Source License 1.1](LICENSE). You may use, modify and self-host it, including for your own household, family, school or organization. You may not offer it to others as a hosted or managed service. Each version becomes available under the Apache License 2.0 four years after it is published.

This is an independent project. It isn't made, endorsed or certified by Apple, or by the Home Assistant project, and it uses none of their code. HomeKit and Apple Home are trademarks of Apple Inc.
