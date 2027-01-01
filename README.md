# home-nextgen

A small home automation service in Rust: lights, fans, plugs and a door lock, the few rules they follow, Apple Home, and short warnings on a phone. "home-nextgen" is a working title.

**It is an experiment.** There is an image and [a chart](charts/house/README.md) to try it in a cluster. The made-up house has only pretend devices. The drivers for real ones, for ceiling fans on a Bond and for lights, plugs and sensors on Zigbee and Z-Wave (there over MQTT, or through `zwave-lights`), have only met pretend ones so far. Don't connect it to a real lock. A garage door and an alarm are only there as pretend devices.

| Folder | What it holds |
|---|---|
| `crates/bolt` | When the bolt may move, proved for every sequence of events |
| `crates/pin` | When a parent's PIN may be looked at, and whether it unlocks, opens a garage door, turns an alarm off or gives a pass, proved too |
| `crates/rules` | What else the house decides, in plain Rust: no clock, no network, no HomeKit |
| `crates/homekit` | A small HomeKit accessory server |
| `crates/tv` | Whether an Apple TV or a Google TV is on, which the service uses for screen time |
| `crates/zwave-lights` | A program of its own that runs beside Z-Wave JS UI, and lets the service use the chosen lights and plugs there and nothing else |
| `crates/house` | The service that puts them together |
| `charts/house` | [How to run it in a Kubernetes cluster](charts/house/README.md) |
| `docs/` | [The design](docs/design.md), [how it talks to Apple Home](docs/homekit.md), and [how it knows that a TV is on](docs/tv.md) |
| `experiments/` | Checks and measurements that need more than Rust |

## Build

You need [rustup](https://rustup.rs), which fetches the right Rust by itself.

```sh
make setup   # once per clone: the hook that keeps private things out
make check
```

To run the made-up house, on your own computer only:

```sh
cargo run -p house -- new-bridge examples/tide-cottage.toml   # once: makes a setup code
cargo run -p house -- run examples/tide-cottage.toml
```

`experiments/homekit/check-house.sh` pairs with it and tries everything, in about ten seconds. It needs [uv](https://docs.astral.sh/uv/).

## Security

Please report a problem privately: open this repo's **Security** tab, then **Report a vulnerability**. One person maintains this in spare time, so there is no promised response time and no bounty.

## License

Source-available under the [Business Source License 1.1](LICENSE). You may use, modify and self-host it, including for your own household, family, school or organization. You may not offer it to others as a hosted or managed service. Each version becomes available under the Apache License 2.0 four years after it is published.

This is an independent project. It isn't made, endorsed or certified by Apple, or by the Home Assistant project, and it uses none of their code. HomeKit and Apple Home are trademarks of Apple Inc.
