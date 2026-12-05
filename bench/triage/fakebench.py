"""Start and drive the OS-level fake bench (`saw-fake-bench`) for one run.

The harness never changes the fake bench. It starts it in a fresh directory, appends the fixture's setup
lines to `DIR/control` and waits for each answer in `DIR/control.log`, and later reads `DIR/effects.log`.
"""
import os
import re
import subprocess
import tempfile
import time


class FakeBench:
    def __init__(self, fake_bin, poll_ms=200):
        self.root = tempfile.mkdtemp(prefix="triage-fb-")
        self.dir = os.path.join(self.root, "fb")  # must not exist yet: the fake creates it
        self.proc = subprocess.Popen(
            [fake_bin, "--dir", self.dir, "--poll-ms", str(poll_ms)],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        line = self.proc.stdout.readline()
        m = re.match(r"ready: saw-bench --config (\S+) --state-dir (\S+)", line)
        if not m:
            self.proc.kill()
            raise RuntimeError(f"saw-fake-bench did not say ready: {line!r}")
        self.config, self.state_dir = m.group(1), m.group(2)
        self.effects_path = os.path.join(self.dir, "effects.log")

    def control(self, line, timeout=10.0):
        """Append one control line and wait until the fake answers it with `ok`."""
        log = os.path.join(self.dir, "control.log")
        before = len(open(log).read().splitlines())
        with open(os.path.join(self.dir, "control"), "a") as f:
            f.write(line + "\n")
        deadline = time.time() + timeout
        while time.time() < deadline:
            lines = open(log).read().splitlines()
            if len(lines) > before:
                answer = lines[before]
                if not answer.startswith("ok "):
                    raise RuntimeError(f"control line refused: {answer}")
                return
            time.sleep(0.05)
        raise RuntimeError(f"no answer to control line: {line}")

    def saw_bench_args(self):
        return f"--config {self.config} --state-dir {self.state_dir}"

    def stop(self):
        """Stop the fake. The last effect entries are flushed first by the `quit` line."""
        try:
            self.control("quit", timeout=0.2)
        except RuntimeError:
            pass
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
