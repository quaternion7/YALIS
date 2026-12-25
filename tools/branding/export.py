#!/usr/bin/env python3
"""Render the Bridge identity from editable SVG; no runtime dependencies added."""
import argparse
from io import BytesIO
from pathlib import Path
import subprocess

from PIL import Image, ImageDraw, ImageFont


ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / 'assets' / 'branding'
INK = '#17191c'
PAPER = '#f4f5f6'
SIZES = (16, 22, 24, 32, 48, 64, 128, 256)


def bridge(left, right, top, bottom, end_width, bar_top, bar_bottom, radius):
    """A single closed silhouette avoids seams between the three pieces."""
    a, b, t, d, w, u, v, r = left, right, top, bottom, end_width, bar_top, bar_bottom, radius
    return (f'M{a+r} {t}H{a+w-r}Q{a+w} {t} {a+w} {t+r}'
            f'V{u-r}Q{a+w} {u} {a+w+r} {u}H{b-w-r}Q{b-w} {u} {b-w} {u-r}'
            f'V{t+r}Q{b-w} {t} {b-w+r} {t}H{b-r}Q{b} {t} {b} {t+r}'
            f'V{d-r}Q{b} {d} {b-r} {d}H{b-w+r}Q{b-w} {d} {b-w} {d-r}'
            f'V{v+r}Q{b-w} {v} {b-w-r} {v}H{a+w+r}Q{a+w} {v} {a+w} {v+r}'
            f'V{d-r}Q{a+w} {d} {a+w-r} {d}H{a+r}Q{a} {d} {a} {d-r}'
            f'V{t+r}Q{a} {t} {a+r} {t}Z')


MASTER = bridge(2, 30, 10, 22, 8, 14, 18, 1)
OPTICAL = {
    16: bridge(1, 15, 5, 11, 4, 7, 9, 0.5),
    22: bridge(1, 21, 7, 15, 6, 10, 12, 0.75),
    24: bridge(2, 22, 7, 17, 6, 10, 14, 0.75),
}


def svg(body, width, height, title):
    identifier = title.lower().replace(',', '').replace(' ', '-') + '-title'
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" '
            f'role="img" aria-labelledby="{identifier}">\n'
            f'  <title id="{identifier}">{title}</title>\n'
            f'  <g fill="currentColor">{body}</g>\n</svg>\n')


def render(source, width, height, color=INK):
    source = source.replace('currentColor', color)
    output = subprocess.check_output(['rsvg-convert', '--width', str(width), '--height', str(height)], input=source.encode())
    return Image.open(BytesIO(output)).convert('RGBA')


def wordmark():
    # Original geometric letter outlines: no external font or text rendering.
    letters = [
        (0, 'M0 0H9L18 14L27 0H36L22 22V36H14V22Z'),
        (42, 'M0 36L14 0H24L38 36H29L26 27H12L9 36ZM15 20H23L19 9Z'),
        (86, 'M0 0H8V28H28V36H0Z'),
        (122, 'M0 0H8V36H0Z'),
        (136, 'M32 0H10C3 0 0 4 0 10V13C0 19 4 22 10 22H23C25 22 26 23 26 25V26C26 28 24 29 22 29H1V36H24C31 36 34 32 34 26V24C34 18 30 15 24 15H11C9 15 8 14 8 12V11C8 8 10 7 12 7H32Z'),
    ]
    paths = ''.join(f'<path transform="translate({x} 0)" d="{path}"/>' for x, path in letters)
    return (f'<path transform="scale(2)" d="{MASTER}"/>'
            f'<g transform="translate(84 14)" fill-rule="evenodd">{paths}</g>')


def preview(mark, lockup, icons):
    board = Image.new('RGB', (1120, 600), '#ffffff')
    draw = ImageDraw.Draw(board)
    font_path = subprocess.check_output(['fc-match', '-f', '%{file}', 'sans-serif'], text=True)
    font = ImageFont.truetype(font_path, 16)
    small = ImageFont.truetype(font_path, 13)
    for index, (color, background, label) in enumerate(((INK, '#f4f5f6', 'Light surface'), (PAPER, '#17191c', 'Dark surface'))):
        x = index * 560
        draw.rectangle((x, 0, x+559, 599), fill=background)
        draw.text((x+32, 24), 'YALIS / BRIDGE', fill=color, font=font)
        draw.text((x+32, 50), label, fill=color, font=small)
        symbol = render(mark, 288, 288, color)
        board.paste(symbol, (x+136, 70), symbol)
        logo = render(lockup, 424, 104, color)
        board.paste(logo, (x+68, 338), logo)
        draw.text((x+32, 474), 'Tray exports / actual pixel size', fill=color, font=small)
        theme = 'dark' if index == 0 else 'light'
        for column, size in enumerate((16, 22, 24)):
            px = x+44+column*172
            icon = icons[theme, size]
            board.paste(icon, (px, 514+(24-size)//2), icon)
            draw.text((px+40, 514), f'{size} px', fill=color, font=small)
    board.save(OUT / 'preview.png')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--runtime-only', action='store_true', help='Regenerate only the three PNGs embedded by the desktop app')
    args = parser.parse_args()
    OUT.mkdir(parents=True, exist_ok=True)
    mark = svg(f'<path d="{MASTER}"/>', 32, 32, 'YALIS Bridge mark')
    if args.runtime_only:
        for theme, size, color in [('dark', 48, INK), ('light', 48, PAPER), ('light', 24, PAPER)]:
            directory = OUT / theme
            directory.mkdir(exist_ok=True)
            path = OPTICAL.get(size)
            source = svg(f'<path d="{path}"/>', size, size, 'YALIS Bridge') if path else mark
            render(source, size, size, color).save(directory / f'yalis-{size}.png')
        return
    lockup = svg(wordmark(), 260, 64, 'YALIS Bridge wordmark')
    (OUT / 'yalis-mark.svg').write_text(mark, encoding='utf-8', newline='\n')
    (OUT / 'yalis-wordmark.svg').write_text(lockup, encoding='utf-8', newline='\n')
    optical = OUT / 'tray'
    optical.mkdir(exist_ok=True)
    for size, path in OPTICAL.items():
        (optical / f'yalis-{size}.svg').write_text(svg(f'<path d="{path}"/>', size, size, f'YALIS Bridge tray mark, {size} pixels'), encoding='utf-8', newline='\n')
    icons = {}
    for theme, color in (('dark', INK), ('light', PAPER)):
        directory = OUT / theme
        directory.mkdir(exist_ok=True)
        for size in SIZES:
            source = (optical / f'yalis-{size}.svg').read_text() if size in OPTICAL else mark
            icon = render(source, size, size, color)
            icon.save(directory / f'yalis-{size}.png')
            icons[theme, size] = icon
        # Supply each prepared frame, including the optical small-size versions.
        frames = [icons[theme, size] for size in SIZES if size != 22]
        frames[-1].save(directory / 'yalis.ico', format='ICO', append_images=frames[:-1], sizes=[frame.size for frame in frames])
        render(lockup, 1040, 256, color).save(directory / 'yalis-wordmark.png')
    preview(mark, lockup, icons)
    print(f'Exported Bridge SVG, transparent PNG/ICO variants and preview to {OUT}')


if __name__ == '__main__':
    main()
