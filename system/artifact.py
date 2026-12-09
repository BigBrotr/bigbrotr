"""Write .artifact/entry.html: index.html without the document wrapper, for publishing as one Artifact.
Run from the repository root: python3 system/artifact.py"""
import re
from pathlib import Path
R = Path(__file__).resolve().parents[1]
s = (R / "index.html").read_text()
s = re.sub(r"<!doctype html>\s*|</?html[^>]*>\s*|</?head>\s*|</?body>\s*|<meta [^>]*>\s*", "", s, flags=re.I)
out = R / ".artifact" / "entry.html"
out.parent.mkdir(exist_ok=True)
out.write_text(s)
print("wrote", out.relative_to(R))
