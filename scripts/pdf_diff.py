#!/usr/bin/env python3
"""Compare PDF sheets by page number. Save changed regions side by side, before on the left."""

import argparse
import tempfile
from pathlib import Path

from pdf_png import DEFAULT_DPI, pymupdf

try:
    from PIL import Image, ImageChops
except ImportError:
    raise SystemExit("Install Pillow with python3 -m pip install Pillow") from None


def raster(page, dpi):
    pix = page.get_pixmap(dpi=dpi)
    return Image.frombytes("RGB", (pix.width, pix.height), pix.samples)


def compare(old, new, number, dpi, out):
    index = number - 1
    if index >= min(len(old), len(new)):
        doc, state = (new, "added") if index >= len(old) else (old, "removed")
        path = out / f"{number}-{state}.png"
        raster(doc[index], dpi).save(path)
        print(path)
        return

    a, b = old[index], new[index]
    before, after = raster(a, dpi), raster(b, dpi)
    if a.rect != b.rect:
        for label, sheet in (("before", before), ("after", after)):
            path = out / f"{number}-{label}.png"
            sheet.save(path)
            print(path, "resized", sheet.size)
        return

    box = ImageChops.difference(before, after).getbbox()
    if box is None:
        print(number, "unchanged")
        return

    # Keep a quarter inch of surrounding geometry for orientation.
    x, y, right, bottom = box
    pad = dpi // 4
    box = (max(0, x - pad), max(0, y - pad),
           min(before.width, right + pad), min(before.height, bottom + pad))
    before, after = before.crop(box), after.crop(box)
    width, height = before.size
    pair = Image.new("RGB", (2 * width + 2, height), "gray")
    pair.paste(before, (0, 0))
    pair.paste(after, (width + 2, 0))
    path = out / f"{number}-before-after.png"
    pair.save(path)
    print(path, "crop (px)", box)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before")
    parser.add_argument("after")
    parser.add_argument("--dpi", type=int, default=DEFAULT_DPI)
    args = parser.parse_args()
    if args.dpi <= 0:
        parser.error("--dpi must be positive")
    with pymupdf.open(args.before) as old, pymupdf.open(args.after) as new:
        Path("render").mkdir(exist_ok=True)
        out = Path(tempfile.mkdtemp(prefix="diff.", dir="render"))
        for number in range(1, max(len(old), len(new)) + 1):
            compare(old, new, number, args.dpi, out)
        if not any(out.iterdir()):
            out.rmdir()


if __name__ == "__main__":
    main()
