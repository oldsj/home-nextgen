#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = ["aiohomekit==4.0.1", "cryptography==51.0.1"]
#
# [tool.uv]
# exclude-newer = "7 days"
# ///
"""What Apple Home would see when the helper or the service dies. Starts and stops both by itself.

    uv run --script restarts.py
"""

import asyncio
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.dont_write_bytecode = True
from check import Check, logging  # noqa: E402

PORT = 51828
logging.disable(logging.CRITICAL)


async def main():
    with tempfile.TemporaryDirectory(prefix="tide") as folder:
        sock = f"{folder}/s"
        running = {}

        def start(name):
            args = {"service": ["pretend-service.ts", sock, str(PORT)], "helper": ["helper.ts", sock, folder]}[name]
            running[name] = subprocess.Popen(["node", *args], cwd=HERE)

        def crash(name):
            running[name].send_signal(signal.SIGKILL)
            running[name].wait()

        async def until(what, seconds=20):
            begin = time.monotonic()
            while time.monotonic() - begin < seconds:
                if await what():
                    return f"{(time.monotonic() - begin) * 1000:.0f} ms"
                await asyncio.sleep(0.02)
            return f"not within {seconds} s"

        async def ask(name="light.on"):
            """One read, as Apple Home would see it."""
            try:
                answer = await check.pairing.get_characteristics([check.ids[name]])
                return answer[check.ids[name]]
            except Exception as error:  # noqa: BLE001 we want to see it
                return {"no connection": type(error).__name__}

        async def answers():
            return "value" in await ask()

        async def on(value):
            return await check.pairing.put_characteristics([(*check.ids["light.on"], value)])

        check = Check(PORT, "101-48-005")
        try:
            start("service"), start("helper")

            async def up():
                try:
                    (await asyncio.open_connection("127.0.0.1", PORT))[1].close()
                    return True
                except OSError:
                    return False

            print("both started, port open after", await until(up))
            await check.pair()
            await check.list_accessories()
            await on(True)
            print("light on:", await ask())

            crash("service")
            await asyncio.sleep(0.2)
            begin = time.monotonic()
            print("service dead, read:", await ask(), f"in {(time.monotonic() - begin) * 1000:.0f} ms")
            print("service dead, write:", await on(False))
            print("service dead, connection still open:", check.pairing.is_connected)
            print("service dead, helper still running:", running["helper"].poll() is None)
            start("service")
            print("service restarted, reads work after", await until(answers), await ask())

            running["service"].send_signal(signal.SIGSTOP)
            begin = time.monotonic()
            print("service hangs, read:", await ask(), f"in {(time.monotonic() - begin) * 1000:.0f} ms")
            running["service"].send_signal(signal.SIGCONT)
            print("service goes on, reads work after", await until(answers))

            crash("helper")
            await asyncio.sleep(0.2)
            print("helper dead, connection open:", bool(check.pairing.is_connected))
            print("helper dead, service still running:", running["service"].poll() is None)
            start("helper")
            print("helper restarted, reads work after", await until(answers), "with the same pairing")
        finally:
            for process in running.values():
                process.kill()
            if check.pairing:
                await check.pairing.shutdown()


asyncio.run(main())
