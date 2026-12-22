#!/usr/bin/env python3
"""Fetch the same paths from the canonical server and from mezcal-rs and compare.

  scripts/compare-api.py <canonical-base-url> <mezcal-rs-base-url> <paths-file>

Both servers must be at the same height. Before comparing, the things the
canonical server does not pin down are normalised:

  * row ids (`id` of a mezcal, `id` of an event): they count the canonical
    process's restarts, not anything on chain;
  * the order of rows it returns from unordered queries or tied sorts: holders
    with equal balances, an address's utxo list, events of one transaction,
    balances of one output;
  * holder balances past 2^53, which the canonical server rounds through a
    double (compared as doubles);
  * timestamps in /rpc/info.
"""
import json, sys, urllib.request, urllib.error
canon, rs, paths = sys.argv[1].rstrip("/"), sys.argv[2].rstrip("/"), [l.strip() for l in open(sys.argv[3]) if l.strip()]

def fetch(base, path):
    try:
        r = urllib.request.urlopen(base + path, timeout=60); return r.status, r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()

def strip_ids(v):
    if isinstance(v, dict):
        is_mezcal = "mezcal_protocol_id" in v
        is_event = "from_address" in v and "to_address" in v
        return {k: strip_ids(x) for k, x in v.items() if not (k == "id" and (is_mezcal or is_event))}
    if isinstance(v, list): return [strip_ids(x) for x in v]
    return v

def canon_json(v): return json.dumps(v, sort_keys=True, ensure_ascii=False)

def normalise(path, body):
    try: v = json.loads(body)
    except Exception: return ("raw", body[:200])
    v = strip_ids(v)
    if path.startswith("/mezcal/rpc/info") and isinstance(v, list):
        return [{k: x for k, x in row.items() if k not in ("createdAt", "updatedAt")} for row in sorted(v, key=lambda r: r["name"])]
    if "/etchings/holders/" in path and isinstance(v, dict) and "holders" in v:
        v["holders"] = sorted(([h["address"], float(h["balance"])] for h in v["holders"]), key=lambda h: (-h[1], h[0]))
    if path.startswith("/mezcal/utxos/") and isinstance(v, list):
        v = sorted(v, key=canon_json)
    if "/balances/utxo/" in path and isinstance(v, dict) and "balances" in v:
        v["balances"] = dict(sorted(v["balances"].items()))
    if "/events/address/" in path and isinstance(v, dict) and isinstance(v.get("data"), list):
        out, run, cur = [], [], None
        for e in v["data"]:
            if e.get("transaction") != cur:
                out += sorted(run, key=canon_json); run, cur = [], e.get("transaction")
            run.append(e)
        v["data"] = out + sorted(run, key=canon_json)
    return v

def key_order(v):
    """Key order matters to nobody's parser, but it is part of matching the shape."""
    if isinstance(v, dict): return [(k, key_order(x)) for k, x in v.items()]
    if isinstance(v, list): return [key_order(x) for x in v[:1]]
    return None

same = shape_only = 0; bad = []
for path in paths:
    (sc, bc), (sr, br) = fetch(canon, path), fetch(rs, path)
    nc, nr = normalise(path, bc), normalise(path, br)
    if sc == sr and canon_json(nc) == canon_json(nr):
        same += 1
        try:
            holders = "/etchings/holders/" in path or path.startswith("/mezcal/utxos/")
            if not holders and key_order(strip_ids(json.loads(bc))) != key_order(strip_ids(json.loads(br))): shape_only += 1; bad.append((path, "key order differs", "", ""))
        except Exception: pass
    else:
        bad.append((path, f"status {sc} vs {sr}", canon_json(nc)[:300], canon_json(nr)[:300]))
print(f"{len(paths)} paths: {same - shape_only} identical, {len(bad)} differing")
for path, why, a, b in bad[:25]:
    print(f"  {path}\n    {why}\n    canonical: {a}\n    mezcal-rs: {b}")
sys.exit(1 if bad else 0)
