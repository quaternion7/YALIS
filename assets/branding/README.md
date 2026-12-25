# Bridge mark

The window uses the light and dark 48 px PNGs. The tray uses the light 24 px
PNG as its base. The mark and wordmark SVGs provide scalable artwork.

To regenerate the embedded PNGs, run `python3 tools/branding/export.py --runtime-only`
with Pillow and `rsvg-convert` installed. Running the exporter without arguments
also generates the full icon set, wordmarks and a preview for design work.
