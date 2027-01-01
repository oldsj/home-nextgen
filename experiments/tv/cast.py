"""Check both directions without discovery, a real TV or a network. Run with check-cast.sh."""

from contextlib import contextmanager
from pathlib import Path
from queue import Queue
from select import select
from subprocess import PIPE, Popen
from uuid import UUID

from pychromecast import Chromecast
from pychromecast.const import CAST_TYPE_CHROMECAST
from pychromecast.models import CastInfo, HostServiceInfo


@contextmanager
def run(*args):
    with Popen(args, stdin=PIPE, stdout=PIPE, text=True) as program:
        try:
            yield program
        finally:
            program.kill()


def line(program):
    if not select([program.stdout], [], [], 8)[0]:
        raise TimeoutError("no answer")
    word = program.stdout.readline().strip()
    if not word:
        raise RuntimeError("program ended")
    return word


def tell(program, word):
    print(word, file=program.stdin, flush=True)


def ours():
    print("Our reader with castv2")
    with run("node", "cast.cjs") as tv:
        assert line(tv) == "ready"
        with run("cast", "127.0.0.1:8009") as reader:
            for word, expected in [("", "On"), ("standby", "Off"), ("missing", "Unknown(Odd)")]:
                if word:
                    tell(tv, word)
                report = line(reader)
                while report.startswith("Unknown(Starting)"):
                    report = line(reader)
                assert report.startswith(expected + ",")
                assert "Private" not in report and "ABCDEF01" not in report
                print("  ok", expected)


class Listener:
    def __init__(self):
        self.answers = Queue()

    def new_cast_status(self, status):
        self.answers.put(status.is_stand_by)


def theirs():
    print("PyChromecast with our pretend TV")
    with run("pretend_cast") as tv:
        host, port = "127.0.0.1", int(line(tv))
        info = CastInfo({HostServiceInfo(host, port)}, UUID(int=1), "Chromecast", "Cove",
                        host, port, CAST_TYPE_CHROMECAST, "Google")
        reader = Chromecast(info, tries=1, timeout=5)
        listener = Listener()
        reader.register_status_listener(listener)
        reader.start()
        try:
            for word, expected in [("", False), ("standby", True), ("on", False)]:
                if word:
                    tell(tv, word)
                assert listener.answers.get(timeout=8) is expected
                print("  ok", word or "on")
        finally:
            reader.disconnect()


if any(p.name != "lo" and (p / "operstate").read_text().strip() == "up" for p in Path("/sys/class/net").iterdir()):
    raise SystemExit("Run with check-cast.sh")
ours()
theirs()
