#!/usr/bin/env python3
"""Opt-in finite native routing check. Never saves PCM or changes audio defaults."""
import argparse
import json
import math
import os
from pathlib import Path
import queue
import signal
import struct
import subprocess
import sys
import threading
import time

OUTPUT = "YalisProofClientOutput"
MIC = "yalis_host_microphone"


def pactl(*args):
    return subprocess.check_output(["pactl", *args], text=True, timeout=5).strip()


def defaults():
    return [pactl("get-default-sink"), pactl("get-default-source")]


def stop(children):
    for child in reversed(children):
        try:
            os.killpg(child.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
    for child in reversed(children):
        try:
            child.wait(timeout=3)
        except subprocess.TimeoutExpired:
            os.killpg(child.pid, signal.SIGKILL)
            child.wait(timeout=2)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--execute", action="store_true")
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--profile", type=Path)
    parser.add_argument("--peer-cert", type=Path)
    parser.add_argument("--bind", default="127.0.0.1:25192")
    parser.add_argument("--seconds", type=int, default=20)
    parser.add_argument("--output", type=Path, default=Path(".local/audio-proof/live"))
    args = parser.parse_args()
    if not 5 <= args.seconds <= 90:
        parser.error("Use a finite 5..90-second media window")
    if not args.execute:
        print(json.dumps({"executes_audio": False, "client_output": "isolated generated stereo",
                          "host_microphone": MIC, "saved_pcm": False,
                          "defaults_changed": False, "seconds": args.seconds}))
        return
    if not all([args.binary, args.profile, args.peer_cert]):
        parser.error("Explicit binary, private local profile and public peer certificate required")
    # Consent must name live Host mic capture and a brief quiet speaker tone.
    before = defaults()
    if OUTPUT in pactl("list", "short", "sinks") or MIC in pactl("list", "short", "sources"):
        raise RuntimeError("A proof endpoint already exists; inspect ownership before retrying")
    args.output.mkdir(parents=True, exist_ok=True)
    ready_file = args.output / "ready.json"
    ready_file.unlink(missing_ok=True)
    modules = []
    wrapper_modules = []
    children = []
    stopped = threading.Event()
    for sig in [signal.SIGINT, signal.SIGTERM]:
        signal.signal(sig, lambda _sig, _frame: stopped.set())
    meter = {"samples": 0, "square": 0, "peak": 0}

    def spawn(command, **kwargs):
        child = subprocess.Popen(command, start_new_session=True, **kwargs)
        children.append(child)
        return child

    with (args.output / "linux.log").open("w", encoding="utf-8", newline="\n") as log:
        try:
            modules.append(pactl("load-module", "module-null-sink", f"sink_name={OUTPUT}",
                                 "rate=48000", "channels=2",
                                 'sink_properties=\'device.description="YALIS Generated Output Proof" priority.session=0\''))
            # Keep the stdin pipe open, but do not capture/buffer pre-roll while
            # the remote process enumerates or initializes its devices.
            lazy_capture = """import os,sys,time
from pathlib import Path
log=Path(sys.argv[1]);deadline=time.monotonic()+60
while not log.exists() or '\"audio_media_ready\"' not in log.read_text():
 if time.monotonic()>=deadline:sys.exit(3)
 time.sleep(.01)
os.execvp('parec',sys.argv[2:])
"""
            recorder = spawn([sys.executable, "-c", lazy_capture, str(args.output / "linux.log"),
                              "parec", f"--device={OUTPUT}.monitor", "--raw", "--format=s16le",
                              "--rate=48000", "--channels=2", "--latency-msec=20"],
                             stdout=subprocess.PIPE, stderr=log)
            wrapper = spawn([sys.executable, str(Path(__file__).with_name("linux-virtual-mic.py")),
                             "--execute", "--seconds", str(args.seconds + 30), "--",
                             str(args.binary.resolve()), "listen", "--role", "client",
                             "--profile", str(args.profile.resolve()), "--peer-cert", str(args.peer_cert.resolve()),
                             "--bind", args.bind, "--seconds", str(args.seconds), "--source", "stdin", "--sink", "stdout"],
                            stdin=recorder.stdout, stdout=subprocess.PIPE, stderr=log)
            recorder.stdout.close()
            lines = queue.Queue(maxsize=1)
            threading.Thread(target=lambda: lines.put(wrapper.stdout.readline(4096)), daemon=True).start()
            metadata = json.loads(lines.get(timeout=12))
            wrapper_modules = metadata["owned_modules"]
            if metadata["source_ready"] != MIC:
                raise RuntimeError("Unexpected proof source")
            sources = json.loads(pactl("--format=json", "list", "sources"))
            source = next(s for s in sources if s["name"] == MIC)
            if source["description"] != "YALIS Host Microphone":
                raise RuntimeError("Virtual microphone description mismatch")
            if defaults() != before:
                raise RuntimeError("Session policy selected a different default; ending proof")
            monitor = None

            def read_meter():
                pending = b""
                while not stopped.is_set():
                    data = monitor.stdout.read(4096)
                    if not data:
                        break
                    data = pending + data
                    end = len(data) // 2 * 2
                    for (value,) in struct.iter_unpack("<h", data[:end]):
                        meter["samples"] += 1
                        meter["square"] += value * value
                        meter["peak"] = max(meter["peak"], abs(value))
                    pending = data[end:]

            meter_thread = None
            until = time.monotonic() + args.seconds + 30
            while '"audio_listening"' not in (args.output / "linux.log").read_text():
                if wrapper.poll() is not None or time.monotonic() >= until:
                    raise RuntimeError("Finite audio listener did not become ready")
                time.sleep(0.05)
            ready_file.write_text(json.dumps({"ready": True, "source": "YALIS Host Microphone",
                                              "audio_defaults_preserved": True}) + "\n", newline="\n")
            print(json.dumps({"event": "live_audio_ready", "seconds": args.seconds}), flush=True)
            tone = None
            while not stopped.is_set() and time.monotonic() < until:
                text = (args.output / "linux.log").read_text()
                if tone is None and '"audio_media_ready"' in text:
                    monitor = spawn(["parec", f"--device={MIC}", "--raw", "--format=s16le",
                                     "--rate=48000", "--channels=1", "--latency-msec=20"],
                                    stdout=subprocess.PIPE, stderr=log)
                    meter_thread = threading.Thread(target=read_meter, daemon=True)
                    meter_thread.start()
                    # Let the isolated monitor attach before its generated tone.
                    time.sleep(0.1)
                    tone = spawn(["pacat", "--playback", f"--device={OUTPUT}", "--raw", "--format=s16le",
                                  "--rate=48000", "--channels=2", "--latency-msec=20"], stdin=subprocess.PIPE, stderr=log)

                    def generated_tone():
                        try:
                            for frame in range(200):
                                samples = ((int(math.sin((frame * 480 + n) * math.tau * hz / 48000) * 650))
                                           for n in range(480) for hz in [440, 660])
                                tone.stdin.write(b"".join(struct.pack("<h", value) for value in samples))
                            tone.stdin.close()
                        except (BrokenPipeError, OSError):
                            pass

                    threading.Thread(target=generated_tone, daemon=True).start()
                if wrapper.poll() is not None:
                    break
                time.sleep(0.05)
            completed = []
            for line in (args.output / "linux.log").read_text().splitlines():
                if line.startswith('{'):
                    record=json.loads(line)
                    if record.get("event")=="audio_complete":completed.append(record["summary"])
            if len(completed)!=1:
                raise RuntimeError("Audio media window did not finish normally")
            summary=completed[0]
            if summary["received_frames"]==0 or summary["device_errors"] or summary["elapsed_ms"]+500<args.seconds*1000:
                raise RuntimeError("Audio peer ended early or a native device failed")
            stopped.set()
            if monitor is not None:
                monitor.terminate()
                meter_thread.join(timeout=2)
            print(json.dumps({"event": "virtual_microphone_meter", "samples": meter["samples"],
                              "rms": math.sqrt(meter["square"] / max(1, meter["samples"])) / 32768,
                              "peak": meter["peak"] / 32768, "pcm_saved": False}), flush=True)
        finally:
            stopped.set()
            stop(children)
            # Wrapper normally unloads its own modules. If it failed, remove
            # only retained IDs whose arguments still identify our endpoints.
            remaining = {line.split("\t", 1)[0]: line for line in pactl("list", "short", "modules").splitlines()}
            failures = []
            for module in reversed(modules + wrapper_modules):
                description = remaining.get(str(module), "")
                if any(name in description for name in [OUTPUT, "YalisProofMicSink", MIC]):
                    try:
                        pactl("unload-module", str(module))
                    except (OSError, subprocess.SubprocessError) as error:
                        failures.append(str(error))
            ready_file.unlink(missing_ok=True)
            unchanged = defaults() == before
            print(json.dumps({"event": "audio_cleanup", "audio_defaults_preserved": unchanged,
                              "owned_modules_removed": not failures}), flush=True)
            if failures or not unchanged:
                raise RuntimeError("Audio proof cleanup/default verification failed")


if __name__ == "__main__":
    main()
