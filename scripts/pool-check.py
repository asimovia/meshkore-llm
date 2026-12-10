#!/usr/bin/env python3
"""Pool health check: the automated part of W2 (.meshkore/workflows/W2-pool-health-check.md).

Reads the live hub and prints one line per check, PASS / WARN / FAIL, then
what to do for each finding. Exit code 1 when any check FAILs.

    python3 scripts/pool-check.py            # everything, including a real Try it request
    python3 scripts/pool-check.py --no-try   # skip the request (it uses pool time)
    python3 scripts/pool-check.py --logs     # also scan the hub's recent logs (needs `fly`)

Our own machines are named in `.meshkore/credentials/machines.json`
(gitignored: node ids stay off the public repo), for example:

    {"M5 Pro 48 GB": "<id prefix>", "M4 Max 48 GB": "<id prefix>"}

Any node not listed there is reported as a guest (someone else's machine).
"""

import argparse
import json
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

HUB = "https://llm.meshkore.com"
REPO_RAW = "https://raw.githubusercontent.com/asimovia/meshkore-llm"
ROOT = Path(__file__).resolve().parent.parent
MACHINES = ROOT / ".meshkore" / "credentials" / "machines.json"

results = []  # (level, check, detail, fix)


def report(level, check, detail, fix=""):
    results.append((level, check, detail, fix))
    print(f"{level:<4}  {check:<26} {detail}")


def get(path, timeout=20):
    req = urllib.request.Request(path if path.startswith("http") else HUB + path, headers={"user-agent": "pool-check"})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return r.status, dict(r.headers), r.read()


def get_json(path):
    return json.loads(get(path)[2])


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a, **k):
        return None


def head_no_redirect(url):
    opener = urllib.request.build_opener(NoRedirect)
    try:
        r = opener.open(urllib.request.Request(url, method="HEAD", headers={"user-agent": "pool-check"}), timeout=20)
        return r.status, dict(r.headers)
    except urllib.error.HTTPError as e:
        return e.code, dict(e.headers)


def gib(b):
    return f"{(b or 0) / 2**30:.0f} GiB"


def check_status():
    s = get_json("/pool/v1/status")
    state, lending = s.get("state"), s.get("nodes_lending", 0)
    detail = f"state={state} model={s.get('model_id')} gen={s.get('generation')} lending={lending} online={s.get('nodes_online')}"
    if state == "serving" and lending >= 2:
        report("PASS", "pool serving", detail)
    elif state in ("forming", "loading"):
        report("WARN", "pool serving", detail, "A copy is forming: wait 2-3 min and run again. Stuck > 10 min: W2 §5 (forming never ends).")
    else:
        report("FAIL", "pool serving", detail, "Fewer than 2 machines lending or no copy: W2 §5 (not serving).")
    return s


def check_nodes(latest):
    stats = get_json("/pool/v1/stats")
    nodes = stats.get("nodes", [])
    ours = {}
    if MACHINES.exists():
        ours = json.loads(MACHINES.read_text())
    seen = set()
    for n in nodes:
        nid = n.get("id", "")
        label = next((k for k, v in ours.items() if nid.startswith(v)), None)
        if label:
            seen.add(label)
        who = label or "guest"
        caps = n.get("caps") or {}
        hw = f"{caps.get('gpu') or n.get('accelerator')} · {gib(n.get('ram_bytes'))} RAM · {n.get('os')}"
        upd = n.get("update") or {}
        ver = n.get("version", "?")
        base = ver.split("+")[0]
        line = f"[{who}] {n.get('name')} {hw} · v{ver} · role={n.get('role')} · lending={n.get('lending')}"
        if n.get("why"):
            line += f" · why: {n['why']}"
        level, fix = "PASS", ""
        if base != latest:
            level, fix = "WARN", f"Runs {ver}, latest is {latest}: W2 §4 (versions)."
        if upd.get("state") not in (None, "up_to_date", "idle"):
            level, fix = "WARN", f"Update state '{upd.get('state')}' ({upd.get('error') or upd.get('detail') or ''}): W2 §4."
        if n.get("engine") == "failed":
            level, fix = "FAIL", "Engine failed on this machine: W2 §5 (engine failed)."
        if not n.get("lending") and label:
            level = "WARN" if level == "PASS" else level
            fix = fix or "Our machine is online but not lending: turn collaboration on in its app (W2 §5, not lending)."
        report(level, f"node {n.get('name')}", line, fix)
    for label in ours:
        if label not in seen:
            report("WARN", f"machine {label}", "not connected", "Our machine is offline: wake it, open the app, check its node log (W2 §5, offline).")
    return nodes


def check_try():
    body = json.dumps({"prompt": "What is 2+2? Answer in one short sentence."}).encode()
    req = urllib.request.Request(HUB + "/pool/v1/try", data=body, method="POST", headers={"content-type": "application/json", "user-agent": "pool-check"})
    t0 = time.time()
    text, summary, error = "", None, None
    try:
        with urllib.request.urlopen(req, timeout=180) as r:
            ev = None
            for raw in r:
                line = raw.decode("utf-8", "replace").strip()
                if line.startswith("event:"):
                    ev = line[6:].strip()
                elif line.startswith("data:"):
                    data = json.loads(line[5:])
                    if ev == "delta":
                        text += data.get("text", "")
                    elif ev == "done":
                        summary = data.get("summary")
                    elif ev == "error":
                        error = data.get("error")
    except Exception as e:  # noqa: BLE001
        error = str(e)
    secs = time.time() - t0
    if error:
        report("FAIL", "Try it answers", f"error: {error}", "W2 §5 (Try it fails).")
    elif summary and summary.get("completion_tokens", 0) > 0 and summary.get("finish_reason"):
        report("PASS", "Try it answers", f"{text.strip()[:60]!r} · {summary['completion_tokens']} tok · {summary.get('tokens_per_sec') or 0:.1f} tok/s · {secs:.0f} s")
    else:
        report("FAIL", "Try it answers", f"empty answer in {secs:.1f} s: {json.dumps(summary)[:120]}", "The head's engine fails requests: W2 §5 (Compute error).")


def check_events(status):
    req = urllib.request.Request(HUB + "/pool/v1/events", headers={"accept": "text/event-stream", "user-agent": "pool-check"})
    try:
        with urllib.request.urlopen(req, timeout=10) as r:
            ev = None
            for raw in r:
                line = raw.decode("utf-8", "replace").strip()
                if line.startswith("event:"):
                    ev = line[6:].strip()
                elif line.startswith("data:") and ev == "stats":
                    d = json.loads(line[5:])
                    ok = d.get("generation") == status.get("generation")
                    report("PASS" if ok else "WARN", "live feed (SSE)", f"stats frame, gen={d.get('generation')}",
                           "" if ok else "Feed and /status disagree: run again; if it persists, the hub feed is stale (W2 §5).")
                    return
    except Exception as e:  # noqa: BLE001
        report("FAIL", "live feed (SSE)", f"no stats frame: {e}", "Dashboard is not live: W2 §5 (live data).")
        return
    report("FAIL", "live feed (SSE)", "stream ended with no stats frame", "W2 §5 (live data).")


def check_downloads():
    d = get_json("/pool/v1/downloads")
    latest = None
    for os_ in ("macos", "windows", "linux"):
        code, h = head_no_redirect(f"{HUB}/download/{os_}")
        loc = h.get("Location") or h.get("location") or ""
        if code not in (301, 302, 307, 308) or not loc:
            report("FAIL", f"download {os_}", f"HTTP {code}", "W2 §7 (downloads).")
            continue
        c2, h2 = head_no_redirect(loc)
        size = int(h2.get("Content-Length") or h2.get("content-length") or 0)
        m = re.search(r"(\d+\.\d+\.\d+)", loc)
        latest = latest or (m.group(1) if m else None)
        ok = c2 == 200 and size > 1_000_000
        report("PASS" if ok else "FAIL", f"download {os_}", f"{loc.rsplit('/', 1)[-1]} · HTTP {c2} · {size / 2**20:.0f} MiB",
               "" if ok else "The file behind the link is missing or empty: W2 §7.")
    for f in ("install.sh", "install.ps1"):
        try:
            code, _, body = get(f"/{f}")
            ok = code == 200 and len(body) > 200
        except Exception:  # noqa: BLE001
            ok, code = False, "error"
        report("PASS" if ok else "FAIL", f"one-command {f}", f"HTTP {code}", "" if ok else "W2 §7.")
    return latest or (d.get("version") if isinstance(d, dict) else None)


def check_source_guide(latest):
    try:
        _, _, body = get("/docs/join.md")
    except Exception as e:  # noqa: BLE001
        report("FAIL", "source guide", f"join.md not served: {e}", "W2 §7.")
        return
    md = body.decode()
    commit = re.search(r"git checkout ([0-9a-f]{7,40})", md)
    engine = re.search(r"\bB=b(\d+)", md)
    if not commit:
        report("WARN", "source guide", "join.md names no release commit for source builds", "W2 §7 (source guide).")
        return
    try:
        _, _, conf = get(f"{REPO_RAW}/{commit.group(1)}/client/tray/src-tauri/tauri.conf.json")
        ver = json.loads(conf).get("version")
    except Exception as e:  # noqa: BLE001
        report("FAIL", "source guide", f"commit {commit.group(1)} not readable on GitHub: {e}", "Push the commit or fix the guide (W2 §7).")
        return
    ok = ver == latest
    report("PASS" if ok else "FAIL", "source guide", f"commit {commit.group(1)} = v{ver}, engine b{engine.group(1) if engine else '?'}, latest v{latest}",
           "" if ok else "The guide builds another version than the published one: update join.md (W2 §7).")


def check_logs():
    try:
        out = subprocess.run(["fly", "logs", "-a", "meshkore-agents-host", "--no-tail"], capture_output=True, text=True, timeout=60).stdout
    except Exception as e:  # noqa: BLE001
        report("WARN", "hub logs", f"fly not available: {e}")
        return
    out = re.sub(r"\x1b\[[0-9;]*m", "", out)
    hub = [l for l in out.splitlines() if "hyverk-pool-hub" in l]
    errs = sum("Compute error" in l or "status=500" in l for l in hub)
    reforms = sum("reforming the cluster" in l for l in hub)
    ends = {}
    for l in hub:
        m = re.search(r"Pool session ended node=(\w+)", l)
        if m:
            ends[m.group(1)] = ends.get(m.group(1), 0) + 1
    flappers = {k: v for k, v in ends.items() if v >= 3}
    level = "FAIL" if errs >= 4 else ("WARN" if errs or flappers or reforms else "PASS")
    report(level, "hub logs (recent)", f"{len(hub)} lines · 500s={errs} · reforms={reforms} · sessions ended={ends}",
           "500s: W2 §5 (Compute error). A node ending sessions again and again: W2 §5 (flapping)." if level != "PASS" else "")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--no-try", action="store_true")
    ap.add_argument("--logs", action="store_true")
    a = ap.parse_args()
    print(f"Pool check · {time.strftime('%Y-%m-%d %H:%M:%S')} · {HUB}\n")
    status = check_status()
    latest = check_downloads()
    check_nodes(latest or "?")
    check_events(status)
    if not a.no_try:
        check_try()
    check_source_guide(latest)
    if a.logs:
        check_logs()
    todo = [r for r in results if r[0] != "PASS"]
    print(f"\n{len(results) - len(todo)} pass · {sum(r[0] == 'WARN' for r in results)} warn · {sum(r[0] == 'FAIL' for r in results)} fail")
    for level, check, _, fix in todo:
        if fix:
            print(f"  {level} {check}: {fix}")
    sys.exit(1 if any(r[0] == "FAIL" for r in results) else 0)


if __name__ == "__main__":
    main()
