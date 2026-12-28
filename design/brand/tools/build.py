"""Copy the BigBrotr mark into brand/ for use outside the site.

Run from the design/ folder, after study/tools/mark.py and study/tools/mark_px.py --share:

    python3 brand/tools/build.py            copy the files
    python3 brand/tools/build.py --check    exit 1 if a file in brand/ differs from its source

There is one drawing: study/tools/mark.py writes every file of the mark into study/system/mark/.
This tool copies the files that a reader outside the site needs, with the same names, so that the
brand files can never drift from the mark of the site. Standard library only.
"""
import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MARK = ROOT.parent / "study" / "system" / "mark"
SVG = ["mark.svg", "mark-white.svg", "mark-night.svg", "glyph.svg",
       "small.svg", "small-white.svg", "small-night.svg",
       "small-16.svg", "small-16-white.svg", "small-16-night.svg", "favicon.svg",
       "wordmark.svg", "lockup.svg", "lockup-dark.svg", "lockup-stacked.svg", "lockup-stacked-dark.svg"]
FILES = {MARK / name: ROOT / "svg" / name for name in SVG}
FILES[MARK / "share.png"] = ROOT / "png" / "social-card.png"
FILES[MARK / "mark.png"] = ROOT / "png" / "mark.png"


def main(check):
    stale = []
    for src, dst in FILES.items():
        if dst.exists() and dst.read_bytes() == src.read_bytes():
            continue
        if check:
            stale.append(str(dst.relative_to(ROOT)))
        else:
            dst.parent.mkdir(exist_ok=True)
            shutil.copyfile(src, dst)
            print(dst.relative_to(ROOT))
    keep = set(FILES.values())
    extra = [p for p in (ROOT / "svg").glob("*.svg") if p not in keep]
    for p in extra:
        if check:
            stale.append(f"{p.relative_to(ROOT)} (no source)")
        else:
            p.unlink()
            print("removed", p.relative_to(ROOT))
    if stale:
        print("stale: " + ", ".join(stale))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main("--check" in sys.argv))
