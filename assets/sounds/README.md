# Event sounds

The desktop tray embeds four packs of 48 kHz mono PCM. Soft uses short tones,
Pebble uses mallet sounds, Vector uses pitch sweeps, and Echo adds two repeats.
All packs share the ascending and descending two-note edge-toggle cues.

Default volume is 40%. Switch pitch follows the destination's position in the
device order, starting at 0.80× with a 0.20 increment. Offline slots retain
their position. Connect and disconnect cues keep their original pitch.

Run `python3 tools/sounds/export.py` to rebuild the optional packs and edge
cues. Pass `--preview-directory` with an output path to generate comparisons.
