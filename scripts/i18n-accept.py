#!/usr/bin/env python3
"""SEO80 · record that the Spanish twin of a hub page matches its English source.

After translating a change in server/pool-hub/site/<page>.html into
site/es/<page>.html, run:  python3 scripts/i18n-accept.py <page>.html [...]
It stores the English file's FNV-1a hash in site/es/_sources.json; the
`spanish_twins_in_step` test in src/site.rs fails whenever an English page
changes without this step (runbook: workflows/W15-bilingual-content).
"""
import json
import sys
from pathlib import Path

SITE = Path(__file__).resolve().parents[1] / "server/pool-hub/site"
SOURCES = SITE / "es/_sources.json"


def fnv(b: bytes) -> str:
    h = 0xCBF29CE484222325
    for x in b:
        h = ((h ^ x) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return f"{h:016x}"


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    data = json.loads(SOURCES.read_text()) if SOURCES.exists() else {}
    for name in sys.argv[1:]:
        if not (SITE / "es" / name).exists():
            sys.exit(f"no Spanish twin site/es/{name}: translate it first")
        data[name] = fnv((SITE / name).read_bytes())
    SOURCES.write_text(json.dumps(data, indent=1, sort_keys=True) + "\n")
    print("recorded:", ", ".join(sys.argv[1:]))
