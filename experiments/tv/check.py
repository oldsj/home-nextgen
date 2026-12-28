"""Our client with pyatv's pretend Apple TV, then pyatv with our pretend TV. See check.sh, which runs it.

Both TVs are pretend ones, and the container has no network but its own.
"""

import asyncio
import contextlib
import os
import sys
import tempfile
from pathlib import Path

import pyatv
from pyatv.conf import AppleTV, ManualService
from pyatv.const import PowerState, Protocol
from pyatv.exceptions import PairingError
from pyatv.interface import DeviceListener, PowerListener
from pyatv.protocols.companion.api import SystemStatus
from tests.fake_device.companion import (
    FakeCompanionServiceFactory,
    FakeCompanionState,
    FakeCompanionUseCases,
)
from tests.fake_udns import FakeUdns, companion_service

THEIR_CODE = "1111"  # pyatv's pretend TV always has this one
OUR_CODE = "2580"
# Our client looks for a port only with this. Nothing here is real, and the container has no network.
NO_PORT = "--real-tv-and-its-owner-said-yes"
wrong = 0


def check(what: str, good: bool, instead: object = "") -> None:
    global wrong
    wrong += not good
    print(f"  {'ok   ' if good else 'WRONG'} {what}{'' if good else f': {instead}'}")


async def run(*words: str) -> asyncio.subprocess.Process:
    pipe = asyncio.subprocess.PIPE
    return await asyncio.create_subprocess_exec(*words, stdin=pipe, stdout=pipe, stderr=pipe)


async def line(program: asyncio.subprocess.Process, within: float = 10) -> str:
    try:
        return (await asyncio.wait_for(program.stdout.readline(), within)).decode().strip()
    except TimeoutError:
        return "nothing"


async def pair(address: str, code: str, keys: Path, *more: str) -> bool | str:
    """With our client: true, or what it said. Once in 256 times it asks to start again."""
    for _ in range(3):
        program = await run("tv", "pair", address, str(keys), *more)
        out, error = await program.communicate(f"{code}\n".encode())
        if b"TryAgain" not in error:
            break
    good = program.returncode == 0 and out.endswith(b"paired\n")
    return good or error.decode().strip()


async def ours_with_their_tv(folder: Path) -> None:
    print("Our client with pyatv's pretend TV:")
    loop = asyncio.get_running_loop()
    state = FakeCompanionState()
    tv = FakeCompanionServiceFactory(state, None, loop)
    await tv.start(False)
    address = f"127.0.0.1:{tv.port}"
    keys = folder / "keys"

    said = await pair("192.0.2.9", THEIR_CODE, keys)
    check("without the owner's yes, only a TV on this computer", "--real-tv" in str(said), said)
    said = await pair("127.0.0.1", THEIR_CODE, keys)
    check("and there only at a port that somebody named", "--real-tv" in str(said), said)
    said = await pair(address, "1112", keys)
    check("a wrong code doesn't pair", said == "Error: WrongCode" and not state.has_paired, said)
    check("and leaves no file", not keys.exists())
    # Without a port, so our client has to ask for it, where every TV answers: port 5353.
    names = FakeUdns(loop)
    names.add_service(companion_service("Cove", port=tv.port))
    await loop.create_datagram_endpoint(lambda: names, local_addr=("127.0.0.1", 5353))
    said = await pair("127.0.0.1", THEIR_CODE, keys, NO_PORT)
    check("the right code does, with the port from DNS", said is True, said)
    check("one question was enough", names.request_count == 1, names.request_count)
    check("only the owner can read the keys", keys.stat().st_mode & 0o777 == 0o600)

    client = await run("tv", "watch", "127.0.0.1", str(keys), NO_PORT)
    said = await line(client)
    check("the TV is on", " On," in said, said)
    check("it knows who we are", bool(state.system_info and state.system_info["_i"]), state.system_info)
    check("the session is for the remote", state.service_type == "com.apple.tvremoteservices", state.service_type)
    check("in the newer way too", state.tv_rc_protocol_version == "1.2", state.tv_rc_protocol_version)
    news = {"SystemStatus", "TVSystemStatus"}
    check("we asked for its news, and nothing else", state.interests == news, state.interests)
    steps = [(SystemStatus.Asleep, " Off,"), (SystemStatus.Screensaver, " On,"), (SystemStatus.Asleep, " Off,")]
    for status, expected in steps:
        FakeCompanionUseCases(state).set_system_status(status)
        said = await line(client)
        check(f"{status.name} is {expected.strip(' ,').lower()}", expected in said, said)
    for service in list(state.clients):
        service.transport.abort()
    said = await line(client)
    check("cut off is unknown, not off", " Unknown(Unreachable)," in said, said)
    said = await line(client)
    check("it comes back by itself", " Off," in said, said)
    # What a remote would do. Nobody pressed, touched, launched or typed anything.
    nothing = (state.latest_button, state.active_app, state.open_url, state.active_account, state.touch_width)
    check("the TV got no orders", state.powered_on and nothing == (None, None, None, None, 0), nothing)
    client.kill()
    await client.wait()
    await tv.cleanup()


class Listener(PowerListener, DeviceListener):
    def __init__(self) -> None:
        self.power: asyncio.Queue[PowerState] = asyncio.Queue()
        self.gone = asyncio.Event()

    def powerstate_update(self, old_state: PowerState, new_state: PowerState) -> None:
        self.power.put_nowait(new_state)

    def connection_lost(self, exception: Exception) -> None:
        self.gone.set()

    def connection_closed(self) -> None:
        self.gone.set()


async def theirs_with_our_tv() -> None:
    print("pyatv with our pretend TV:")
    loop = asyncio.get_running_loop()
    port = 49152
    tv = await run("pretend_tv", str(port))
    await line(tv)
    service = ManualService("cove", Protocol.Companion, port, {})
    config = AppleTV("127.0.0.1", "Cove")
    config.add_service(service)

    async def pair_with(code: str) -> bool:
        pairing = await pyatv.pair(config, Protocol.Companion, loop)
        try:
            await pairing.begin()
            pairing.pin(int(code))
            await pairing.finish()
            return pairing.has_paired
        except PairingError:
            return False
        finally:
            await pairing.close()

    check("a wrong code doesn't pair", not await pair_with("2581"))
    # Pairing begins with random numbers, and once in some hundred times it takes a second try.
    paired = await pair_with(OUR_CODE) or await pair_with(OUR_CODE)
    check("the right code does", paired)
    if not paired:
        return
    atv = await pyatv.connect(config, loop)
    listener = Listener()
    atv.power.listener = atv.listener = listener
    check("the TV is on", atv.power.power_state == PowerState.On, atv.power.power_state)
    for word, expected in [("sleep", PowerState.Off), ("saver", PowerState.On), ("sleep", PowerState.Off)]:
        tv.stdin.write(f"{word}\n".encode())
        said = None
        with contextlib.suppress(TimeoutError):
            said = await asyncio.wait_for(listener.power.get(), 10)
        check(f"`{word}` is {expected.name.lower()}", said == expected, said)
    tv.stdin.write(b"cut\n")
    with contextlib.suppress(TimeoutError):
        await asyncio.wait_for(listener.gone.wait(), 10)
    check("cut off ends the connection", listener.gone.is_set())
    await asyncio.gather(*atv.close())
    tv.stdin.close()
    await tv.wait()


async def main() -> None:
    others = [name for name in os.listdir("/sys/class/net") if name != "lo"]
    up = [name for name in others if Path(f"/sys/class/net/{name}/operstate").read_text().strip() == "up"]
    if up:
        sys.exit("There is a network here. Run it with check.sh.")
    with tempfile.TemporaryDirectory() as folder:
        await ours_with_their_tv(Path(folder))
    await theirs_with_our_tv()
    print("NO: see the lines with WRONG." if wrong else "YES: both understand each other.")
    sys.exit(bool(wrong))


asyncio.run(main())
