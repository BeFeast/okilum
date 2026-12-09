import json, statistics, sys
from pathlib import Path
out = Path(sys.argv[1])
keys = ["window_platform_create", "gpu_pipeline_warmup_wait", "window_first_draw", "document_first_paint"]
for log in sorted(out.glob("read/*/*/round*/home/*/reader-diagnostic.log")):
    parts = log.relative_to(out).parts
    rows = {}
    for line in log.read_text(errors="replace").splitlines():
        try: r = json.loads(line)
        except ValueError: continue
        rows.setdefault(r.get("phase"), r)
    def v(k):
        r = rows.get(k)
        if not r: return None
        d = r.get("details") or {}
        return round(d.get("duration_ms", d.get("waited_ms", r["elapsed_ms"])), 1) if k != "document_first_paint" else round(r["elapsed_ms"], 1)
    w = (rows.get("gpu_pipeline_warmup") or {}).get("details") or {}
    print("/".join(parts[1:4]), {k: v(k) for k in keys}, "warmup:", w.get("outcome"), w.get("reason"), round(w.get("duration_ms", 0), 1))
