"""Regenerate approved optional tones and comparison previews."""
import argparse
import math
from pathlib import Path
import struct
import wave

RATE = 48000
EVENTS = ("connect", "disconnect", "switch")


def write_wave(path, samples):
    with wave.open(str(path), "wb") as output:
        output.setparams((1, 2, RATE, 0, "NONE", "not compressed"))
        output.writeframes(struct.pack("<" + "h" * len(samples), *samples))


def read_wave(path):
    with wave.open(str(path), "rb") as source:
        return list(struct.unpack(
            "<" + "h" * source.getnframes(), source.readframes(source.getnframes())
        ))


def pebble(notes):
    duration = max(start + 0.15 for start, frequency in notes)
    samples = []
    for index in range(int(RATE * duration)):
        value = 0.0
        for start, frequency in notes:
            elapsed = index / RATE - start
            if 0 <= elapsed < 0.15:
                attack = 1 - math.exp(-elapsed / 0.0018)
                decay = math.exp(-elapsed / 0.028) * min(1.0, (0.15 - elapsed) / 0.01)
                body = math.sin(2 * math.pi * frequency * elapsed)
                overtone = (0.23 * math.sin(2 * math.pi * frequency * 2.76 * elapsed)
                            * math.exp(-elapsed / 0.012))
                value += attack * decay * (body + overtone)
        samples.append(value)
    peak = max(map(abs, samples))
    return [round(sample * 1152 / peak) for sample in samples]


def vector(low, high, duration):
    samples = []
    slope = math.log(high / low) / duration
    for index in range(round(RATE * duration)):
        elapsed = index / RATE
        phase = 2 * math.pi * low * math.expm1(slope * elapsed) / slope
        attack = 1 - math.exp(-elapsed / 0.008)
        release = math.sin(math.pi * elapsed / duration) ** 0.8
        body = math.sin(phase) + 0.12 * math.sin(2 * phase) * math.exp(-elapsed / 0.06)
        samples.append(attack * release * body)
    peak = max(map(abs, samples))
    return [round(sample * 1152 / peak) for sample in samples]


def echo(low, high, duration):
    dry = []
    slope = math.log(high / low) / duration
    for index in range(round(RATE * duration)):
        elapsed = index / RATE
        phase = 2 * math.pi * low * math.expm1(slope * elapsed) / slope
        envelope = ((1 - math.exp(-elapsed / 0.006))
                    * math.sin(math.pi * elapsed / duration) ** 1.15)
        dry.append(envelope * (math.sin(phase) + 0.08 * math.sin(2 * phase)))
    delay = round(RATE * (duration + 0.02))
    wet = [0.0] * (len(dry) + 2 * delay)
    for repeat, gain in enumerate((1.0, 0.50, 0.25)):
        for index, sample in enumerate(dry):
            wet[index + repeat * delay] += sample * gain
    peak = max(map(abs, wet))
    return [round(sample * 1152 / peak) for sample in wet]


def edge_toggle(enabled):
    """Approved ascending/descending two-pip cue, at the existing 40% level."""
    notes = [(0, 520 if enabled else 880), (0.075, 880 if enabled else 520)]
    samples = []
    for index in range(round(RATE * 0.17)):
        value = 0.0
        for start, frequency in notes:
            elapsed = index / RATE - start
            if 0 <= elapsed < 0.09:
                envelope = ((1 - math.exp(-elapsed / 0.003))
                            * math.exp(-elapsed / 0.023)
                            * min(1.0, (0.09 - elapsed) / 0.012))
                value += envelope * (math.sin(2 * math.pi * frequency * elapsed)
                                     + 0.12 * math.sin(4 * math.pi * frequency * elapsed))
        samples.append(value)
    peak = max(map(abs, samples))
    return [round(sample * 1152 / peak) for sample in samples]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--preview-directory", type=Path)
    args = parser.parse_args()
    assets = Path(__file__).resolve().parents[2] / "assets/sounds"
    for enabled, name in [(True, "edge-on"), (False, "edge-off")]:
        write_wave(assets / f"{name}.wav", edge_toggle(enabled))
    output = assets / "pebble"
    output.mkdir(parents=True, exist_ok=True)
    notes = {
        "connect": [(0, 660), (0.085, 880)],
        "disconnect": [(0, 660), (0.085, 440)],
        "switch": [(0, 740)],
    }
    for name, sequence in notes.items():
        write_wave(output / f"{name}.wav", pebble(sequence))
    for pack, synth, tones in [
        ("vector", vector, [(390, 990, 0.23), (890, 330, 0.23), (530, 850, 0.12)]),
        ("echo", echo, [(290, 1350, 0.15), (1250, 260, 0.15), (420, 1080, 0.09)]),
    ]:
        directory = assets / pack
        directory.mkdir(parents=True, exist_ok=True)
        for name, tone in zip(EVENTS, tones):
            write_wave(directory / f"{name}.wav", synth(*tone))
    if args.preview_directory:
        args.preview_directory.mkdir(parents=True, exist_ok=True)
        for pack in ("soft", "pebble", "vector", "echo"):
            joined = [0] * int(RATE * 0.15)
            for name in EVENTS:
                path = (assets if pack == "soft" else assets / pack) / f"{name}.wav"
                joined += read_wave(path) + [0] * int(RATE * 0.55)
            write_wave(args.preview_directory / f"{pack}-preview.wav", joined)
    print(assets)


if __name__ == "__main__":
    main()
