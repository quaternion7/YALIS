"""Measure generated signals across two real audio workers on guest loopback."""
import array
import json
import math
from pathlib import Path
import subprocess as sp
import threading
import time

assert "yalis.features=1" in Path("/proc/cmdline").read_text().split()
assert Path("/etc/hostname").read_text().strip() == "yalis-guest"
worker = "/opt/yalis/yalis-audio-worker"
children = []
modules = []


def pulse(*args):
    return sp.check_output(["pactl", *args], text=True, timeout=4).strip()


def spawn(*args, **kw):
    child = sp.Popen(args, **kw)
    children.append(child)
    return child


def start(role, peer, source, sink, address=None):
    profile = str(Path(role).resolve())
    cert = json.loads(sp.check_output([worker, "identity", peer]))["certificate"]
    config = Path(role + ".json")
    config.write_text(json.dumps(dict(bind="127.0.0.1:0", host=role == "host", profile=profile,
                                      certificate=cert, peer=address, source=source, sink=sink)))
    child = spawn(worker, "--run", str(config), stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE)
    child.stdin.write(b"A")
    child.stdin.flush()
    line = child.stderr.readline()
    hello = json.loads(line)
    assert hello["event"] == "audio_waiting", hello
    return child, "127.0.0.1:" + str(hello["port"])


def watch(child):
    samples = bytearray()

    def receive():
        while chunk := child.stdout.read(4096):
            samples.extend(chunk)

    threading.Thread(target=receive, daemon=True).start()
    return samples


def level(samples, channels, hz, channel=0):
    # Measure short windows so audio clock corrections cannot cancel the tone.
    data = array.array("h", samples[-96000 * channels:])[channel::channels]
    step = math.tau * hz / 48000
    values = []
    for offset in range(0, len(data) - 2400, 2400):
        chunk = data[offset:offset + 2400]
        real = sum(x * math.cos(step * n) for n, x in enumerate(chunk))
        imag = sum(x * math.sin(step * n) for n, x in enumerate(chunk))
        values.append(math.hypot(real, imag) / 1200)
    return round(sorted(values)[len(values) // 2]) if values else 0


def test():
    modules.append(pulse("load-module", "module-null-sink", "sink_name=fixture", "rate=48000", "channels=2"))
    modules.append(pulse("load-module", "module-null-sink", "sink_name=yalis_audio_mic_sink",
                         "rate=48000", "channels=1", "sink_properties='priority.session=0 yalis.audio.owner=yalis'"))
    modules.append(pulse("load-module", "module-remap-source", "master=yalis_audio_mic_sink.monitor",
                         "source_name=yalis_host_microphone", "channels=1", "remix=no",
                         "source_properties='priority.session=0 yalis.audio.owner=yalis'"))
    time.sleep(1)
    assert "fixture" in sp.check_output([worker, "devices"], text=True)
    # Only the generated test monitor and named virtual mic may be opened.
    mic = watch(spawn("parec", "-d", "yalis_host_microphone", "--raw", "--channels=1",
                      "--rate=48000", "--format=s16le", "--latency-msec=25", stdout=sp.PIPE))
    tone = array.array("h", (int(1400 * math.sin(math.tau * 440 * n / 48000))
                             for n in range(4800) for _ in range(2))).tobytes()
    player = spawn("pacat", "-d", "fixture", "--raw", "--channels=2", "--format=s16le",
                   "--rate=48000", "--latency-msec=25", stdin=sp.PIPE)

    def play():
        try:
            for _ in range(160):
                player.stdin.write(tone)
        except (BrokenPipeError, ValueError):
            pass

    threading.Thread(target=play, daemon=True).start()
    host, socket = start("host", "client", "tone", "stdout")
    output = watch(host)
    client, _ = start("client", "host", "pulse-monitor:fixture", "pulse-playback:yalis_audio_mic_sink", socket)
    time.sleep(5)
    def levels():
        return level(output, 2, 440), level(output, 2, 440, 1), level(mic, 1, 660)

    high = levels()
    for role in ("host", "client"):
        Path(role, "receive-level.json").write_text('{"percent":50}')
    time.sleep(2)
    low = levels()
    for child in (host, client):
        if child.poll() is not None:
            raise RuntimeError(child.stderr.read()[-500:])
    for channel, before, after in zip(("left_440Hz", "right_440Hz", "mic_660Hz"), high, low):
        print(f"YALIS_CHECK {channel} amplitude={before} half_volume={after}", flush=True)
        assert before > 100 and 0.35 < after / before < 0.65
    for child in (client, host):
        child.stdin.close()
        child.wait(timeout=3)

    # Use the same private test signal as a mono Host input. A separate
    # null sink measures the Host's stereo rendering with no live endpoints.
    modules.append(pulse("load-module", "module-remap-source", "master=fixture.monitor",
                         "source_name=fixture_mic", "channels=1"))
    modules.append(pulse("load-module", "module-null-sink", "sink_name=fixture_headphones",
                         "rate=48000", "channels=2"))
    time.sleep(0.5)
    assert "fixture_mic" in sp.check_output([worker, "devices"], text=True)
    headphones = watch(spawn("parec", "-d", "fixture_headphones.monitor", "--raw", "--channels=2",
                             "--rate=48000", "--format=s16le", "--latency-msec=25", stdout=sp.PIPE))
    host, addr = start("host", "client", "pulse-source:fixture_mic", "pulse-playback:fixture_headphones")
    client, _ = start("client", "host", "pulse-monitor:fixture", "stdout", addr)
    received = watch(client)
    time.sleep(3)
    reverse = [level(headphones, 2, 440, c) for c in range(2)] + [level(received, 1, 440)]
    print(f"YALIS_CHECK linux_host_audio left_right_mic={reverse}", flush=True)
    assert min(reverse) > 100
    for child in (client, host):
        child.stdin.close()
        child.wait(timeout=3)


try:
    test()
finally:
    for process in reversed(children):
        if process.poll() is None:
            process.kill()
        process.wait()
    for module in reversed(modules):
        pulse("unload-module", module)
