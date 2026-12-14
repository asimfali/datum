#!/usr/bin/env python3
"""Render PDF pages, or a region above a figure caption, to PNG for visual checks.

Part of the mandatory visual acceptance loop for drawing work: the GOST source
figures and the produced sheets are compared as images, never by prose alone.

Usage:
    scripts/pdf_png.py FILE.pdf --pages 1,3-4 [--dpi 200] [--out /tmp/sheet-{}.png]
    scripts/pdf_png.py FILE.pdf --above-label "Рисунок 67" [--band 260] \
        [--half left|right] [--dpi 300] --out /tmp/fig67.png

`--above-label` crops the band above the caption line (a figure sits above its
"Рисунок N" caption); `--half` limits the crop to one half of the page width,
for pages that carry two figures side by side.
"""

import argparse
import pathlib
import re
import sys

try:
    import pymupdf
except ImportError:
    sys.exit("pymupdf is required: pip install --user --break-system-packages pymupdf")


DEFAULT_DPI = 200


def parse_pages(spec: str, count: int) -> list[int]:
    pages: list[int] = []
    for part in spec.split(","):
        part = part.strip()
        if not part:
            continue
        if "-" in part:
            lo, hi = part.split("-")
            pages.extend(range(int(lo) - 1, min(int(hi), count)))
        else:
            pages.append(int(part) - 1)
    return [p for p in pages if 0 <= p < count]


def save(pix: "pymupdf.Pixmap", out: str) -> None:
    path = pathlib.Path(out)
    path.parent.mkdir(parents=True, exist_ok=True)
    pix.save(str(path))
    print(path, f"{pix.width}x{pix.height}")


def render_pages(doc: "pymupdf.Document", args: argparse.Namespace) -> None:
    template = args.out or str(pathlib.Path("/tmp") / f"{pathlib.Path(doc.name).stem}-page{{}}.png")
    for page in (parse_pages(args.pages, len(doc)) if args.pages else range(len(doc))):
        pix = doc[page].get_pixmap(dpi=args.dpi)
        save(pix, template.format(page + 1))


# Verified scan regions in PDF points, with one-based page numbers.
FIGURES = {
    "2.305-2008": {
        13: (10, (60, 62, 438, 342)),
        14: (10, (85, 344, 385, 424)),
        15: (11, (48, 54, 252, 330)),
        42: (18, (170, 200, 340, 324)),
    },
    "2.307-2011": {
        60: (26, (59, 115, 197, 254)),
        61: (26, (225, 115, 346, 254)),
        62: (26, (360, 115, 514, 254)),
        65: (27, (142, 134, 380, 279)),
    },
}


def render_figure(doc, number, args):
    standard = pathlib.Path(doc.name).stem
    region = FIGURES.get(standard, {}).get(number)
    if region:
        page, rect = region
        clip = pymupdf.Rect(rect)
    else:
        matches = []
        for sheet in doc:
            for block in sheet.get_text("dict", flags=pymupdf.TEXTFLAGS_TEXT)["blocks"]:
                for line in block["lines"]:
                    text = "".join(span["text"] for span in line["spans"])
                    if re.fullmatch(rf"Рисунок\s*{number}", text.strip()):
                        matches.append((sheet.number + 1, pymupdf.Rect(line["bbox"])))
        if len(matches) != 1:
            sys.exit(f"Figure {number}: {len(matches)} exact captions. Check the scan manually.")
        page, caption = matches[0]
        clip = caption_clip(doc[page - 1], caption, args)
    print(f"{standard}, figure {number}, PDF page {page}")
    save(doc[page - 1].get_pixmap(dpi=args.dpi, clip=clip),
         f"render/gost/{standard}-fig{number}.png")


def caption_clip(page, rect, args):
    width = page.rect.width
    left = width / 2 if args.half == "right" else 20.0
    right = width / 2 if args.half == "left" else width - 20.0
    return pymupdf.Rect(left, max(rect.y0 - args.band, 0), right, rect.y1 + 5)


def render_above_label(doc: "pymupdf.Document", args: argparse.Namespace) -> None:
    found = False
    pages = parse_pages(args.pages, len(doc)) if args.pages else range(len(doc))
    for page in pages:
        hits = doc[page].search_for(args.above_label)
        if not hits:
            continue
        clip = caption_clip(doc[page], hits[0], args)
        save(doc[page].get_pixmap(dpi=args.dpi, clip=clip), args.out)
        found = True
        break
    if not found:
        sys.exit(f"label {args.above_label!r} not found on the requested pages")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("pdf", type=pathlib.Path, help="PDF path or standard number with --fig")
    parser.add_argument("--fig", type=int, nargs="+", help="GOST figure numbers, e.g. 61 65")
    parser.add_argument("--pages", help="1-based pages, e.g. 1,3-4 (default: all)")
    parser.add_argument("--dpi", type=int, default=DEFAULT_DPI)
    parser.add_argument("--out", help="output PNG path; {} is the 1-based page number")
    parser.add_argument("--above-label", help='crop the band above this caption, e.g. "Рисунок 67"')
    parser.add_argument("--band", type=float, default=260, help="crop height above the caption, in points")
    parser.add_argument("--half", choices=["left", "right"], help="limit the crop to one page half")
    args = parser.parse_args()
    if args.fig:
        if args.out or args.pages or args.above_label:
            parser.error("--fig chooses its own pages, captions and output names")
        if not re.fullmatch(r"\d+\.\d+-\d{2}(?:\d{2})?", str(args.pdf)):
            parser.error("expected a standard number such as 2.307-2011")
        source = pathlib.Path("render/gost") / f"{args.pdf}.pdf"
        if not source.is_file():
            sys.exit(f"Missing standard: {source}")
        with pymupdf.open(source) as doc:
            for number in args.fig:
                render_figure(doc, number, args)
        return
    if args.above_label and not args.out:
        sys.exit("--above-label requires --out")

    doc = pymupdf.open(args.pdf)
    if args.above_label:
        render_above_label(doc, args)
    else:
        render_pages(doc, args)


if __name__ == "__main__":
    main()
