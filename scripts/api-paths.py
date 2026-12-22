#!/usr/bin/env python3
"""Sample API paths to compare, from an index export (either side's dump dir).

  scripts/api-paths.py <dump-dir> [seed] > paths.txt
"""
import random, sys
d = sys.argv[1]; rnd = random.Random(int(sys.argv[2]) if len(sys.argv) > 2 else 1)
rows = lambda name: [l.rstrip("\n").split("\t") for l in open(f"{d}/{name}.tsv")]
mezcals, balances, utxos, events = rows("mezcals"), rows("balances"), rows("utxos"), rows("events")
out = []
E = "/mezcal/etchings"
out += [f"{E}/all", f"{E}/all?limit=500", f"{E}/all?page=2&limit=10", f"{E}/all?status=in-progress&limit=500", f"{E}/all?status=completed&limit=500",
        f"{E}/all?status=COMPLETED", f"{E}/all?status=bogus", f"{E}/all?q=ta", f"{E}/all?q=%20TA%20", f"{E}/all?q=zzzz", f"{E}/all?page=abc&limit=xyz",
        f"{E}/all?limit=0", f"{E}/all?limit=99999", f"{E}/all?page=0", f"{E}/all?page=-3", f"{E}/all?page=1.5&limit=4", f"{E}/all?page=1e1&limit=2",
        f"{E}/all?page=1&page=2", f"{E}/all?limit=0x10", f"{E}/all?page=999", f"{E}/all?q=beaner", f"{E}/info/nope", f"{E}/info/1:1", f"{E}/info/TACO",
        f"{E}/info/01:0", f"{E}/holders/nope", f"{E}/holders/taco?limit=5", f"{E}/holders/taco?page=3&limit=7", f"{E}/holders/1:0?limit=99999"]
for m in mezcals:
    out += [f"{E}/info/{m[0]}", f"{E}/info/{m[2]}", f"{E}/holders/{m[0]}?limit=3000"]
holders = sorted({b[0] for b in balances})
big = sorted({b[0] for b in balances if int(b[2]) > 0}, key=lambda a: -sum(1 for b in balances if b[0] == a))[:15]
sample = big + rnd.sample(holders, min(120, len(holders)))
B = "/mezcal/balances"
for a in sample:
    out += [f"{B}/address/{a}", f"{B}/address/all/{a}", f"/mezcal/utxos/{a}"]
for a in big[:6]:
    out += [f"{B}/address/{a}?page=2&limit=1", f"{B}/address/{a}?limit=0", f"{B}/address/{a}?limit=500&page=x", f"{B}/address/{a}?page=0x2&limit=1"]
for b in rnd.sample(balances, 80):
    out += [f"{B}/address/{b[0]}/{b[1]}"]
# addresses that held something once: senders of transfers, checked against every mezcal they touched
past = [(e[5], e[3]) for e in events if e[0] == "2"]
for a, m in rnd.sample(sorted(set(past)), 80):
    out += [f"{B}/address/{a}/{m}"]
out += [f"{B}/address/nobody", f"{B}/address/all/nobody", f"{B}/address/{big[0]}/9:9", f"{B}/address/{big[0]}/x", f"{B}/address/{big[0]}/01:0", "/mezcal/utxos/nobody",
        f"{B}/utxo/zz:1", f"{B}/utxo/{utxos[0][0]}", f"{B}/utxo/{utxos[0][0]}:x", f"{B}/utxo/{utxos[0][0]}:-1", f"{B}/utxo/{utxos[0][0].upper()}:{utxos[0][1]}",
        f"{B}/utxo/{'0' * 64}:0", f"{B}/utxo/{utxos[0][0]}:{utxos[0][1]}/x", f"{B}/utxo/{utxos[0][0]}:{utxos[0][1]}/9:9"]
unspent = [u for u in utxos if u[5] == "\\N"]; spent = [u for u in utxos if u[5] != "\\N"]
for u in rnd.sample(unspent, 60) + rnd.sample(spent, 60) + [u for u in utxos if "," in u[7]][:40]:
    out += [f"{B}/utxo/{u[0]}:{u[1]}", f"{B}/utxo/{u[0]}:{u[1]}/{u[7].split(',')[0].split('=')[0]}"]
# events: addresses whose history lies entirely after the canonical bulk sync, so senders agree
first_seen = {}
for e in events:
    for a in (e[5], e[6]):
        first_seen[a] = min(first_seen.get(a, 10 ** 9), int(e[1]))
late = sorted(a for a, b in first_seen.items() if b > 906400)
for a in rnd.sample(late, min(150, len(late))):
    out += [f"/mezcal/events/address/{a}?limit=500"]
for a in late[:4]:
    out += [f"/mezcal/events/address/{a}", f"/mezcal/events/address/{a}?page=2&limit=3", f"/mezcal/events/address/{a}?limit=0&page=abc", f"/mezcal/events/address/{a}?limit=7abc"]
out += ["/mezcal/events/address/nobody", "/mezcal/events/address/nobody?page=3&limit=9", "/mezcal/rpc/info"]
print("\n".join(dict.fromkeys(out)))
