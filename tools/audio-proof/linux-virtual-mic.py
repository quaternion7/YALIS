#!/usr/bin/env python3
"""Finite virtual microphone proof; never changes OS defaults or existing routes."""
import argparse
import json
import signal
import subprocess
import time

SINK = "YalisProofMicSink"
SOURCE = "yalis_host_microphone"


def pactl(*args):
    return subprocess.check_output(["pactl", *args], text=True, timeout=5).strip()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--execute", action="store_true")
    parser.add_argument("--seconds", type=int, default=30)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if not 1 <= args.seconds <= 120:
        parser.error("Proof must last 1..120 seconds")
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not args.execute:
        print(json.dumps({"executes_audio": False, "source": "YALIS Host Microphone",
                          "defaults_changed": False, "seconds": args.seconds}))
        return
    # Readiness check before the first write. Never reuse someone else's modules.
    for kind, name in [("sinks", SINK), ("sources", SOURCE)]:
        if any(line.split()[1] == name for line in pactl("list", "short", kind).splitlines()):
            raise RuntimeError("Proof endpoint already exists; inspect ownership before retrying")
    modules = []
    children = []
    stopped = False

    def stop(_signal, _frame):
        nonlocal stopped
        stopped = True

    signal.signal(signal.SIGINT, stop)
    signal.signal(signal.SIGTERM, stop)
    try:
        modules.append(pactl("load-module", "module-null-sink", f"sink_name={SINK}",
                             "rate=48000", "channels=1",
                             'sink_properties=\'device.description="YALIS Proof Microphone Sink" priority.session=0\''))
        modules.append(pactl("load-module", "module-remap-source", f"master={SINK}.monitor",
                             f"source_name={SOURCE}", "channels=1", "remix=no",
                             'source_properties=\'device.description="YALIS Host Microphone" priority.session=0\''))
        print(json.dumps({"source_ready": SOURCE, "description": "YALIS Host Microphone",
                          "owned_modules": modules}), flush=True)
        if command:
            receiver = subprocess.Popen(command, stdout=subprocess.PIPE)
            children.append(receiver)
            player = subprocess.Popen(["pacat", "--playback", f"--device={SINK}",
                                       "--format=s16le", "--rate=48000", "--channels=1",
                                       "--latency-msec=20"], stdin=receiver.stdout)
            children.append(player)
            receiver.stdout.close()
        until = time.monotonic() + args.seconds
        while not stopped and time.monotonic() < until:
            if any(child.poll() is not None for child in children):
                break
            time.sleep(0.05)
    finally:
        for child in children:
            if child.poll() is None:
                child.terminate()
        for child in children:
            try:
                child.wait(timeout=2)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait(timeout=2)
        failures = []
        for module in reversed(modules):
            try:
                pactl("unload-module", module)
            except (OSError, subprocess.SubprocessError) as error:
                failures.append(str(error))
        if failures:
            raise RuntimeError("Owned endpoint cleanup failed: " + "; ".join(failures))


if __name__ == "__main__":
    main()
