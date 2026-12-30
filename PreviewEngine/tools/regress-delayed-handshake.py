#!/usr/bin/env python3
"""Preview watchdog regression: slow engine startup is not an idle engine.

Usage: PreviewEngine/tools/regress-delayed-handshake.py <dir with pitex-preview and pitex-preview-xetex>

The engine is started through a wrapper that waits longer than the 20 s
watchdog before the real engine handshakes, as a cold format generation
does. The first update and a second unsaved update must publish without
a watchdog kill. A document that loops without asking the driver for
anything must still fail as stuck, no sooner than 20 s after the
handshake. An engine that breaks off or sends a query that makes no
sense is started once more and then reported, and the next edit starts
it again. PATH must contain the TeX distribution (kpsewhich).
"""
import json
import os
import queue
import signal
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

WATCHDOG_S = 20
DELAY_S = WATCHDOG_S + 1
TIMEOUT_S = 180
DOCUMENT = "\\documentclass{article}\n\\begin{document}\nBody %s.\n\\end{document}\n"
LOOP = "\\documentclass{article}\n\\begin{document}\nBody.\n\\def\\x{\\x}\\x\n\\end{document}\n"
# Takes the socket, answers the handshake and asks to read a file that it did not open.
BROKEN_ENGINE = """#!{python}
import os, socket, struct
s = socket.socket(fileno=int(os.environ["TEXPRESSO_FD"]))
s.recv(12)
s.sendall(b"TEXPRESSOC01" + struct.pack("<4s4i", b"READ", 0, 5, 0, 100))
s.recv(1)
"""
KILLED = "watchdog: no engine progress"


class Session:
    def __init__(self, bin_dir, engine, root, out, cache):
        out.mkdir(mode=0o700)
        self.out = out
        self.process = subprocess.Popen(
            [str(bin_dir / "pitex-preview"), "--root", str(root), "--main", "main.tex",
             "--out", str(out), "--cache", str(cache), "--engine", str(engine)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            env=dict(os.environ, PITEX_PREVIEW_PROGRAM="pdflatex"), start_new_session=True,
        )
        self.events = queue.Queue()
        threading.Thread(target=self._read, daemon=True).start()
        self.wait(lambda event: event.get("event") == "ready", 30)

    def _read(self):
        for line in self.process.stdout:
            self.events.put(json.loads(line))
        self.events.put(None)

    def send(self, request):
        self.process.stdin.write((json.dumps(request) + "\n").encode())
        self.process.stdin.flush()

    def wait(self, accept, timeout):
        deadline = time.monotonic() + timeout
        while True:
            event = self.events.get(timeout=max(0.0, deadline - time.monotonic()))
            if event is None:
                raise RuntimeError(f"helper exited; driver log:\n{self.log()}")
            if event.get("event") == "error":
                raise RuntimeError(f"helper error {event}")
            if accept(event):
                return event

    def outcome(self, generation):
        return self.wait(
            lambda event: event.get("event") in ("published", "failed") and event.get("generation") == generation
            and (event["event"] == "failed" or event.get("complete")),
            TIMEOUT_S,
        )

    def log(self):
        path = self.out / "driver.log"
        return path.read_text(errors="replace") if path.exists() else ""

    def close(self):
        try:
            os.killpg(self.process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        self.process.wait()


def main():
    bin_dir = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory(prefix="pitex-delayed-handshake-") as temp:
        temp = Path(temp)
        root, cache = temp / "project", temp / "cache"
        root.mkdir()
        cache.mkdir()
        main_tex = root / "main.tex"
        engine = temp / "slow-engine"
        engine.write_text(f'#!/bin/sh\nsleep {DELAY_S}\nexec "{bin_dir / "pitex-preview-xetex"}" "$@"\n')
        engine.chmod(0o755)

        main_tex.write_text(DOCUMENT % "saved")
        session = Session(bin_dir, engine, root, temp / "out-slow", cache)
        try:
            for generation, files in [(1, []), (2, [{"path": str(main_tex), "text": DOCUMENT % "unsaved"}])]:
                session.send({"op": "update", "generation": generation, "files": files, "closed": []})
                event = session.outcome(generation)
                if event["event"] != "published" or event["errors"] != 0 or KILLED in session.log():
                    raise RuntimeError(f"generation {generation}: {event}\n{session.log()}")
                print(f"PASS generation {generation} published after a {DELAY_S} s engine start")
        finally:
            session.close()

        main_tex.write_text(LOOP)
        session = Session(bin_dir, engine, root, temp / "out-loop", cache)
        try:
            started = time.monotonic()
            session.send({"op": "update", "generation": 1, "files": [], "closed": []})
            event = session.outcome(1)
            elapsed = time.monotonic() - started
            if event["event"] != "failed" or event.get("code") != "stuck" or KILLED not in session.log():
                raise RuntimeError(f"looping document: {event}\n{session.log()}")
            if elapsed < DELAY_S + WATCHDOG_S:
                raise RuntimeError(f"stuck after {elapsed:.1f} s, before {WATCHDOG_S} s of idle after the handshake")
            print(f"PASS a looping engine still fails as stuck ({elapsed:.1f} s after the update)")
        finally:
            session.close()

        main_tex.write_text(DOCUMENT % "saved")
        for name, broken in [("exits", "#!/bin/sh\nexit 1\n"), ("breaks the protocol", BROKEN_ENGINE.format(python=sys.executable))]:
            engine.write_text(broken)
            session = Session(bin_dir, engine, root, temp / ("out-" + name.split()[0]), cache)
            try:
                session.send({"op": "update", "generation": 1, "files": [], "closed": []})
                event = session.outcome(1)
                starts = session.log().count("[process] launched")
                if event["event"] != "failed" or event.get("code") != "crashed" or starts != 2:
                    raise RuntimeError(f"an engine that {name}: {starts} starts, {event}\n{session.log()}")
                engine.write_text(f'#!/bin/sh\nexec "{bin_dir / "pitex-preview-xetex"}" "$@"\n')
                session.send({"op": "update", "generation": 2, "files": [{"path": str(main_tex), "text": DOCUMENT % "edited"}], "closed": []})
                event = session.outcome(2)
                if event["event"] != "published" or event["errors"] != 0:
                    raise RuntimeError(f"the edit after an engine that {name}: {event}\n{session.log()}")
                print(f"PASS an engine that {name} is reported after {starts} starts and started again by the next edit")
            finally:
                session.close()


if __name__ == "__main__":
    main()
