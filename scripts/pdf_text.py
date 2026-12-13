#!/usr/bin/env python3
"""Extract the text of a PDF page by page, for searching GOST clauses with rg.

Usage:
    scripts/pdf_text.py FILE.pdf [OUT.txt]

Writes one `===== стр. N =====` block per page. Soft hyphens are dropped and
words broken across a line end are joined back, so `rg "5.11"` finds clauses
the way they read. Falls back with an install hint when pypdf is missing.
"""

import pathlib
import sys

try:
    from pypdf import PdfReader
except ImportError:
    sys.exit("pypdf is required: pip install --user --break-system-packages pypdf")


def main() -> None:
    if not 2 <= len(sys.argv) <= 3:
        sys.exit(__doc__)
    src = pathlib.Path(sys.argv[1])
    dst = pathlib.Path(sys.argv[2]) if len(sys.argv) == 3 else pathlib.Path("/tmp") / f"{src.stem}.txt"

    reader = PdfReader(str(src))
    blocks = []
    for number, page in enumerate(reader.pages, 1):
        text = (page.extract_text() or "").replace("­", "").replace("-\n", "")
        blocks.append(f"\n===== стр. {number} =====\n{text}")
    dst.write_text("\n".join(blocks))
    print(dst, len(reader.pages), "pages")


if __name__ == "__main__":
    main()
