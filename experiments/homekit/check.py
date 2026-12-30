#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = ["aiohomekit==4.0.1", "cryptography==51.0.1"]
#
# [tool.uv]
# exclude-newer = "7 days"
# ///
"""Checks a HomeKit accessory server with a controller that isn't ours (aiohomekit).

    uv run --script check.py --port 51826 --code 101-48-005

The server must be unpaired and show a pretend light, contact sensor, lock and fan. Only this machine is
contacted, and nothing is looked up on the network. Prints one line per step, then a JSON summary as the last
line. Exit code 1 when a step fails. It carries on after a failure unless the rest needs that step, and removes
the pairing it made.

    ... check.py --port 51826 --code 101-48-005 --hold 8 --marks FOLDER

is for measuring: it pairs, connects 8 controllers, each with its own key, and holds them. It creates the files
`paired` and `held` in FOLDER, waits for `next` and then `done` to appear there, and unpairs.

    ... check.py --port 51826 --code 101-48-005 --pair-into FILE
    ... check.py --port 51828 --host ::1 --paired FILE

is for a bridge that moves: the first only pairs and keeps the pairing in FILE. The second takes it from there,
never pairs, and tries the bridge at its new address.
"""

import argparse
import asyncio
import contextlib
import json
import logging
import sys
import tempfile
import time
import uuid
from pathlib import Path

from aiohomekit.characteristic_cache import CharacteristicCacheMemory
from aiohomekit.controller.ip.connection import HomeKitConnection
from aiohomekit.controller.ip.controller import IpController
from aiohomekit.controller.ip.discovery import IpDiscovery
from aiohomekit.controller.ip.pairing import IpPairing
from aiohomekit.exceptions import AuthenticationError, HomeKitException, UnavailableError
from aiohomekit.model import Categories
from aiohomekit.model.characteristics import CharacteristicsTypes as C
from aiohomekit.model.feature_flags import FeatureFlags
from aiohomekit.model.services import ServicesTypes as S
from aiohomekit.model.status_flags import StatusFlags
from aiohomekit.zeroconf import HomeKitService
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

STEP_SECONDS = 15


class Failed(Exception):
    pass


def expect(ok, message):
    if not ok:
        raise Failed(message)


async def end(pairing: IpPairing):
    with contextlib.suppress(HomeKitException):  # it raises the last connection's error once more
        await pairing.shutdown()


class Check:
    def __init__(self, host: str, port: int, code: str | None):
        self.host, self.port, self.code = host, port, code
        # No zeroconf instance: the controller can't look for or announce anything.
        self.controller = IpController(CharacteristicCacheMemory(), None)
        self.data: dict | None = None  # the saved pairing
        self.pairing: IpPairing | None = None
        self.ids: dict[str, tuple[int, int]] = {}
        self.timed = False  # whether the lock only takes timed writes

    def discovery(self) -> IpDiscovery:
        return IpDiscovery(
            self.controller,
            HomeKitService(
                name="pretend", id="02:00:00:00:00:01", model="", feature_flags=FeatureFlags(0),
                status_flags=StatusFlags(1), config_num=1, state_num=1, category=Categories.BRIDGE,
                protocol_version="1.1", type="_hap._tcp.local.", address=self.host, addresses=[self.host], port=self.port,
            ),
        )

    def connection(self, data: dict | None = None) -> IpPairing:
        """A new connection from a saved pairing, as after a controller restarts."""
        return IpPairing(self.controller, dict(data or self.data))

    async def value(self, name: str, pairing: IpPairing | None = None):
        got = (await (pairing or self.pairing).get_characteristics([self.ids[name]]))[self.ids[name]]
        expect("value" in got, f"no value for {name}: {got}")
        return got["value"]

    async def write(self, pairing: IpPairing, **values):
        refused = await pairing.put_characteristics([(*self.ids[k], v) for k, v in values.items()])
        expect(all(r["status"] == 0 for r in refused.values()), f"write refused: {refused}")

    # The steps, in order.

    async def wrong_code_refused(self):
        found = self.discovery()
        try:
            finish = await found.async_start_pairing("wrong")
            await finish("111-22-333" if self.code != "111-22-333" else "031-45-154")
        except AuthenticationError:
            return
        finally:
            await found.close()
        raise Failed("paired with the wrong code")

    async def pair(self):
        found = self.discovery()
        try:
            pairing = await (await found.async_start_pairing("right"))(self.code)
        finally:
            await found.close()
        self.data = dict(pairing.pairing_data)
        self.pairing = pairing

    async def verify(self):
        await self.pairing._ensure_connected()
        expect(self.pairing.connection.is_secure, "the session isn't encrypted")

    async def list_accessories(self):
        accessories = await self.pairing.list_accessories_and_characteristics()
        wanted = {
            "light.on": (S.LIGHTBULB, C.ON),
            "light.brightness": (S.LIGHTBULB, C.BRIGHTNESS),
            "contact": (S.CONTACT_SENSOR, C.CONTACT_STATE),
            "lock.target": (S.LOCK_MECHANISM, C.LOCK_MECHANISM_TARGET_STATE),
            "lock.current": (S.LOCK_MECHANISM, C.LOCK_MECHANISM_CURRENT_STATE),
        }
        maybe = {
            "contact.active": (S.CONTACT_SENSOR, C.STATUS_ACTIVE),
            "contact.fault": (S.CONTACT_SENSOR, C.STATUS_FAULT),
            "leak": (S.LEAK_SENSOR, C.LEAK_DETECTED),
            "leak.active": (S.LEAK_SENSOR, C.STATUS_ACTIVE),
            "leak.fault": (S.LEAK_SENSOR, C.STATUS_FAULT),
        }
        kinds = set()
        for accessory in accessories:
            for service in accessory["services"]:
                kinds.add(service["type"])
                for char in service["characteristics"]:
                    for name, pair in (wanted | maybe).items():
                        if (service["type"], char["type"]) == pair:
                            self.ids.setdefault(name, (accessory["aid"], char["iid"]))
                            if name == "lock.target":
                                self.timed = "tw" in char["perms"]
        missing = sorted(wanted.keys() - self.ids.keys())
        expect(not missing, f"not listed: {', '.join(missing)}")
        expect(kinds & {S.FAN, S.FAN_V2}, "not listed: fan")
        return f"{len(accessories)} accessories"

    async def read(self):
        got = {name: await self.value(name) for name in self.ids}
        expect(got["light.on"] in (0, 1, False, True), f"light.on is {got['light.on']!r}")
        expect(0 <= got["light.brightness"] <= 100, f"light.brightness is {got['light.brightness']!r}")
        for sensor in ("contact", "leak"):  # not every server has these
            expect(got.get(sensor, 0) in (0, 1), f"{sensor} is {got.get(sensor)!r}")
            status = got.get(f"{sensor}.active", True), got.get(f"{sensor}.fault", 0)
            expect(status == (True, 0), f"{sensor} answers, but its status is {status}")
        expect(got["lock.target"] in (0, 1), f"lock.target is {got['lock.target']!r}")
        expect(got["lock.current"] in (0, 1, 2, 3), f"lock.current is {got['lock.current']!r}")

    async def write_light(self):
        on = not await self.value("light.on")
        bright = 42 if await self.value("light.brightness") != 42 else 43
        await self.write(self.pairing, **{"light.on": on, "light.brightness": bright})
        got = bool(await self.value("light.on")), await self.value("light.brightness")
        expect(got == (on, bright), f"wrote {(on, bright)}, read back {got}")

    async def write_lock(self):
        """The lock takes a new target, and the bolt gets there."""
        target = 1 - await self.value("lock.target")
        if self.timed:
            await self.write_timed(target)
        else:
            await self.write(self.pairing, **{"lock.target": target})
        got = await self.value("lock.target")
        expect(got == target, f"wrote {target}, read back {got}")
        for _ in range(50):
            if await self.value("lock.current") == target:
                return "timed" if self.timed else None
            await asyncio.sleep(0.1)
        raise Failed("the bolt didn't get there within 5 s")

    async def write_timed(self, target: int):
        """aiohomekit can't do this by itself. Without the first message, the lock must refuse."""
        aid, iid = self.ids["lock.target"]
        wanted = {"characteristics": [{"aid": aid, "iid": iid, "value": target}]}
        put = self.pairing.connection.put_json
        refused = await put("/characteristics", wanted)
        expect(refused and refused["characteristics"][0]["status"], "a plain write turned a lock that needs a timed one")
        pid = 17648419804431800014  # as large as Apple's
        await put("/prepare", {"ttl": 5000, "pid": pid})
        refused = await put("/characteristics", wanted | {"pid": pid})
        expect(not refused, f"timed write refused: {refused}")

    async def event(self):
        """One connection subscribes, another one writes: a server doesn't send you your own change."""
        on = not await self.value("light.on")
        arrived = asyncio.get_running_loop().create_future()

        def heard(changes):
            if self.ids["light.on"] in changes and not arrived.done():
                arrived.set_result(changes[self.ids["light.on"]])

        stop = self.pairing.dispatcher_connect(heard)
        other = self.connection()
        try:
            refused = await self.pairing.subscribe([self.ids["light.on"]])
            expect(not any(r["status"] for r in refused.values()), f"subscribing refused: {refused}")
            await other.list_accessories_and_characteristics()
            await self.write(other, **{"light.on": on})
            try:
                got = await asyncio.wait_for(arrived, 5)
            except TimeoutError:
                raise Failed("no event within 5 s") from None
            expect(bool(got.get("value")) == on, f"the event says {got}, expected {on}")
        finally:
            stop()
            await end(other)

    async def reconnect(self):
        await end(self.pairing)
        with tempfile.TemporaryDirectory() as folder:
            saved = Path(folder, "pairing.json")
            saved.write_text(json.dumps(self.data))
            self.pairing = self.connection(json.loads(saved.read_text()))
        await self.pairing.list_accessories_and_characteristics()
        await self.value("lock.current")

    async def second_setup_refused(self):
        found = self.discovery()
        try:
            await found.async_start_pairing("second")
        except UnavailableError:
            return
        finally:
            await found.close()
        raise Failed("a second pair-setup was let in while paired")

    async def not_verified_refused(self):
        """Without pair-verify nothing may be read or written."""
        aid, iid = self.ids["lock.target"]
        before = await self.value("lock.target")
        turn = json.dumps({"characteristics": [{"aid": aid, "iid": iid, "value": 1 - before}]}).encode()
        let_in = []
        for what, ask in {
            "list": lambda plain: plain.get("/accessories"),
            "read": lambda plain: plain.get(f"/characteristics?id={aid}.{iid}"),
            "turn the lock": lambda plain: plain.put("/characteristics", turn),
        }.items():
            plain = HomeKitConnection(None, [self.host], self.port)
            try:
                await plain.ensure_connection()
                with contextlib.suppress(HomeKitException):  # refused, or the connection was closed
                    if (await ask(plain)).code < 400:
                        let_in.append(what)
            finally:
                await plain.close()
        if await self.value("lock.target") != before and "turn the lock" not in let_in:
            let_in.append("turn the lock")
        expect(not let_in, f"anyone can {', '.join(let_in)} without pairing")

    async def remove_pairing(self):
        """The pairing goes, its other open session ends with it, and it can't come back."""
        other = self.connection()
        try:
            await other.list_accessories_and_characteristics()
            transport = other.connection.transport
            other.connection.closing = True  # don't reconnect by itself
            await self.pairing.remove_pairing(self.data["iOSPairingId"])
            removed, self.data = self.data, None
            for _ in range(20):
                if transport.is_closing():
                    break
                await asyncio.sleep(0.1)
            open_after = not transport.is_closing()
        finally:
            await end(other)
        late = self.connection(removed)
        try:
            await late._ensure_connected()
        except HomeKitException:
            pass
        else:
            raise Failed("the removed pairing still gets a session")
        finally:
            await end(late)
        expect(not open_after, "the removed pairing's other session stayed open for 2 s")

    async def clean_up(self):
        if self.data:
            pairing = self.connection()
            try:
                await asyncio.wait_for(pairing.remove_pairing(self.data["iOSPairingId"]), 5)
            except Exception as error:  # noqa: BLE001 it's the last thing we do
                print(f"     couldn't unpair: {type(error).__name__}", file=sys.stderr)
            finally:
                await end(pairing)

    STEPS = (
        wrong_code_refused, pair, verify, list_accessories, read, write_light, write_lock, event, reconnect,
        second_setup_refused, not_verified_refused, remove_pairing,
    )

    # For a bridge that moved.
    MOVED = (verify, list_accessories, read, write_light, event)

    async def pair_into(self, file: Path):
        await self.pair()
        await self.verify()
        file.write_text(json.dumps(self.data))
        await end(self.pairing)

    def paired(self, file: Path):
        """The saved pairing, but at this address. A real controller finds that on the network."""
        at = {"AccessoryIP": self.host, "AccessoryIPs": [self.host], "AccessoryPort": self.port}
        self.data = json.loads(file.read_text()) | at
        self.pairing = self.connection()

    async def listening(self) -> bool:
        try:
            _, writer = await asyncio.open_connection(self.host, self.port)
        except OSError:
            print(f"FAIL nothing listens on {self.host}, port {self.port}")
            return False
        writer.close()
        return True

    NEEDED = (pair, verify, list_accessories)

    async def run(self, steps=STEPS) -> bool:
        results, stuck = [], False
        for step in steps:
            name = step.__name__.replace("_", " ")
            if stuck:
                results.append({"step": name, "result": "skipped"})
                print(f"skip {name}")
                continue
            start = time.monotonic()
            why = None
            try:
                note = await asyncio.wait_for(step(self), STEP_SECONDS)
            except TimeoutError:
                note, why = None, f"nothing within {STEP_SECONDS} s"
            except Failed as error:
                note, why = None, str(error)
            except Exception as error:  # noqa: BLE001 whatever it is, the step failed
                note, why = None, f"{type(error).__name__}: {error}"
            ms = round((time.monotonic() - start) * 1000)
            failed = why is not None
            stuck = failed and step in self.NEEDED
            results.append({"step": name, "result": "fail" if failed else "ok", "ms": ms} | ({"why": why} if why else {}))
            print(f"{'FAIL' if failed else 'ok  '} {name} ({ms} ms){f': {why or note}' if why or note else ''}", flush=True)
        if self.pairing:
            await end(self.pairing)
        await self.clean_up()
        ok = all(result["result"] == "ok" for result in results)
        print(json.dumps({"ok": ok, "port": self.port, "steps": results}))
        return ok

    async def hold(self, count: int, marks: Path) -> bool:
        async def until(name):
            while not (marks / name).exists():
                await asyncio.sleep(0.1)

        held = []
        try:
            await self.pair()
            await self.list_accessories()
            await self.pairing.subscribe(self.ids.values())
            (marks / "paired").touch()
            await until("next")
            for _ in range(count - 1):
                key, name = Ed25519PrivateKey.generate(), str(uuid.uuid4())
                public = key.public_key().public_bytes_raw().hex()
                await self.pairing.add_pairing(name, public, "Admin")
                held.append(self.connection(self.data | {
                    "iOSPairingId": name, "iOSDeviceLTPK": public, "iOSDeviceLTSK": key.private_bytes_raw().hex(),
                }))
                await held[-1].list_accessories_and_characteristics()
                await held[-1].subscribe(self.ids.values())
            expect(all(p.is_connected for p in [self.pairing, *held]), "a controller lost its connection")
            (marks / "held").touch()
            await until("done")
            expect(all(p.is_connected for p in [self.pairing, *held]), "a controller lost its connection")
            for pairing in held:
                await self.pairing.remove_pairing(pairing.pairing_data["iOSPairingId"])
            return True
        except (Failed, HomeKitException) as error:
            print(f"FAIL hold: {type(error).__name__}: {error}")
            (marks / "failed").touch()
            return False
        finally:
            for pairing in held:
                await end(pairing)
            if self.pairing:
                await end(self.pairing)
            await self.clean_up()


async def main() -> int:
    args = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    args.add_argument("--port", type=int, required=True)
    args.add_argument("--host", default="127.0.0.1", help="another address of this machine")
    code = args.add_mutually_exclusive_group(required=True)
    code.add_argument("--code", help="the pretend setup code, NNN-NN-NNN")
    code.add_argument("--paired", type=Path, metavar="FILE", help="a pairing from --pair-into, instead of pairing")
    args.add_argument("--pair-into", type=Path, metavar="FILE", help="only pair, and keep the pairing in FILE")
    args.add_argument("--hold", type=int, metavar="N", help="hold N controllers instead of checking")
    args.add_argument("--marks", type=Path, help="with --hold: the folder for the marker files")
    given = args.parse_args()
    logging.disable(logging.CRITICAL)  # the library logs request bodies
    check = Check(given.host, given.port, given.code)
    if not await check.listening():
        return 1
    if given.paired:
        check.paired(given.paired)
        return 0 if await check.run(check.MOVED) else 1
    if given.pair_into:
        await check.pair_into(given.pair_into)
        return 0
    if given.hold:
        return 0 if await check.hold(given.hold, given.marks) else 1
    return 0 if await check.run() else 1


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
