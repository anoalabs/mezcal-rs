#!/usr/bin/env python3
"""Synthetic chains for the state-machine differential test.

Prints one JSON document: {"blocks": [...], "funding": {...}}. Each transaction
carries both its raw hex (for mezcal-rs) and Core's verbose JSON (for the
canonical indexer). Transactions etch, mint, move and burn mezcals in every
way the protocol allows, including the awkward ones: pointers at OP_RETURN,
edicts that overdraw, priced and flex mints that under- and over-pay, mint
windows, name collisions, cenotaphs.

Inputs that crash the canonical indexer outright are avoided, since there is
nothing to compare against: outputs of 1-99 sats, a flex price of 0, a cap of 0.
"""
import hashlib, json, random, struct, sys

seed = int(sys.argv[1]) if len(sys.argv) > 1 else 1
rnd = random.Random(seed)
GENESIS = 898750

CH = "qpzry9x8gf2tvdw0s3jn54khce6mua7l"
def polymod(v):
    g = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3]; c = 1
    for x in v:
        b = c >> 25; c = (c & 0x1ffffff) << 5 ^ x
        for i in range(5): c ^= g[i] if (b >> i) & 1 else 0
    return c
def p2wpkh(h20):
    data, acc, bits = [0], 0, 0
    for b in h20:
        acc = (acc << 8) | b; bits += 8
        while bits >= 5: bits -= 5; data.append((acc >> bits) & 31)
    if bits: data.append((acc << (5 - bits)) & 31)
    hrp = [3, 3, 0, 2, 3]                       # expanded "bc"
    chk = polymod(hrp + data + [0] * 6) ^ 1
    return "bc1" + "".join(CH[d] for d in data + [(chk >> 5 * (5 - i)) & 31 for i in range(6)])

ADDRS = []
for i in range(7):
    h = hashlib.sha256(b"addr%d-%d" % (i, seed)).digest()[:20]
    ADDRS.append((p2wpkh(h), "0014" + h.hex()))
P2PK = "21" + "02" + hashlib.sha256(b"k").hexdigest() + "ac"      # an output Core prints without an address
NAMES = ["agave", "lime", "salt", "worm", "pinata", "a", "x-1", "tequila"]

def push(data):
    n = len(data)
    if n < 0x4c: return bytes([n]) + data
    if n < 0x100: return b"\x4c" + bytes([n]) + data
    return b"\x4d" + struct.pack("<H", n) + data
def op_return(obj_or_bytes):
    data = obj_or_bytes if isinstance(obj_or_bytes, bytes) else json.dumps(obj_or_bytes, separators=(",", ":"), ensure_ascii=False).encode()
    return (b"\x6a" + push(data)).hex()
def varint(n): return bytes([n]) if n < 0xfd else b"\xfd" + struct.pack("<H", n)
def serialize(vin, vout, coinbase_tag=None):
    raw = struct.pack("<i", 2) + varint(len(vin))
    for txid, n in vin:
        sig = coinbase_tag or b""
        raw += bytes.fromhex(txid)[::-1] + struct.pack("<I", n) + varint(len(sig)) + sig + b"\xff\xff\xff\xff"
    raw += varint(len(vout))
    for value, script in vout:
        s = bytes.fromhex(script); raw += struct.pack("<q", value) + varint(len(s)) + s
    raw += struct.pack("<I", 0)
    return raw.hex(), hashlib.sha256(hashlib.sha256(raw).digest()).digest()[::-1].hex()

SCRIPT_ADDR = {s: a for a, s in ADDRS}
def verbose(txid, vin, vout, coinbase):
    vouts = []
    for n, (value, script) in enumerate(vout):
        spk = {"hex": script, "asm": "OP_RETURN x" if script.startswith("6a") else "x", "type": "nulldata" if script.startswith("6a") else "witness_v0_keyhash"}
        if script in SCRIPT_ADDR: spk["address"] = SCRIPT_ADDR[script]
        vouts.append({"value": value / 1e8, "n": n, "scriptPubKey": spk})
    vins = [{"coinbase": "00", "sequence": 0}] if coinbase else [{"txid": t, "vout": n, "sequence": 0} for t, n in vin]
    return {"txid": txid, "hash": txid, "size": 100, "vsize": 100, "version": 2, "locktime": 0, "vin": vins, "vout": vouts}

funding = {}
def fund():
    txid = hashlib.sha256(b"fund%d-%d" % (len(funding), seed)).hexdigest()
    addr, script = rnd.choice(ADDRS)
    funding[txid] = {"vout": [{"value": 0.001, "n": 0, "scriptPubKey": {"hex": script, "address": addr}}]}
    return (txid, 0)

spendable = []        # (txid, vout) of earlier outputs, with or without mezcals
etched = []           # (id string, price terms or None, flex)
def amount(): return rnd.choice(["0", "1", "5", "100", "1000", "100000", str(2 ** 64), str(2 ** 128 - 1), "7", " 12 ", "0x10"])
def window(h):
    c = rnd.random()
    if c < 0.5: return [None, None]
    if c < 0.65: return [h + rnd.randint(-2, 4), None]
    if c < 0.8: return [None, h + rnd.randint(-2, 8)]
    return [h + rnd.randint(-2, 3), h + rnd.randint(0, 10)]
def offsets():
    c = rnd.random()
    if c < 0.6: return [None, None]
    if c < 0.75: return [rnd.randint(0, 4), None]
    if c < 0.9: return [None, rnd.randint(0, 8)]
    return [rnd.randint(0, 3), rnd.randint(0, 9)]

def make_stone(height, index, n_out, pay):
    """A mezcalstone object (or raw bytes for a broken one) plus payments it wants."""
    c = rnd.random()
    if c < 0.04: return b"not json at all"
    if c < 0.08: return {"p": "mezcal", "bogus": 1}                                   # schema cenotaph
    if c < 0.11: return {"p": "mezcal", "edicts": [["1:0", "1", n_out]]}              # edict past the outputs
    if c < 0.13: return {"p": "mezcal", "edicts": [["0:7", "1", 0]]}                  # block zero, non-zero tx
    stone = {"p": rnd.choice(["mezcal", "https://mezcal.sh", "https://t.me/mezcalbtc"])}
    if rnd.random() < 0.22:
        e = {"divisibility": rnd.choice([0, 8, 18]), "premine": rnd.choice(["0", "0", "1000", "21000000", str(2 ** 127)]),
             "mezcal": rnd.choice(NAMES) if rnd.random() < 0.8 else "m%d" % rnd.randint(0, 10 ** 6), "symbol": rnd.choice(["x", "🌵", "ɣ", "\u0000"])}
        c = rnd.random()
        price, flex = None, False
        if c < 0.15: e["terms"] = None
        else:
            t = {"amount": rnd.choice(["1", "10", "1000", "100000000"]), "height": window(height), "offset": offsets()}
            c2 = rnd.random()
            if c2 < 0.5: t["cap"] = rnd.choice(["1", "2", "3", "5", "1000"])
            elif c2 < 0.6: t["cap"] = None
            c3 = rnd.random()
            if c3 < 0.35:
                price = [{"amount": rnd.choice([546, 600, "1000", 2000]), "pay_to": rnd.choice(ADDRS)[0]} for _ in range(rnd.choice([1, 1, 2]))]
                t["price"] = price if rnd.random() < 0.8 or len(price) > 1 else price[0]
            elif c3 < 0.4: t["price"] = []
            if price and rnd.random() < 0.4:
                t["amount"] = "0"; flex = True                                       # flex mint (valid only with one price and no cap)
                price[0]["amount"] = rnd.choice([1, 10, 546])
            elif rnd.random() < 0.05: t["amount"] = "0"                               # zero amount without a price: invalid etching
            e["terms"] = t
        if rnd.random() < 0.3: e["turbo"] = rnd.choice([True, False])
        stone["etching"] = e
        etched.append(("%d:%d" % (height, index), price, flex))
    if rnd.random() < 0.6:
        c = rnd.random()
        if c < 0.75 and etched:
            mid, price, flex = rnd.choice(etched)
            stone["mint"] = mid
            if price and rnd.random() < 0.85:
                for term in price:
                    want = int(term["amount"])
                    paid = want * rnd.choice([1, 1, 1, 2, 3]) + rnd.choice([0, 0, 1, 500]) if rnd.random() < 0.85 else max(want - 1, 100)
                    pay.append((max(paid, 100), next(s for a, s in ADDRS if a == term["pay_to"])))
        elif c < 0.9: stone["mint"] = "1:0"
        else: stone["mint"] = rnd.choice(["%d:%d" % (height, index), "5:5", "0:0", "0001:00"])
    if rnd.random() < 0.45:
        ids = [m[0] for m in etched] + ["1:0", "1:0", "0:0", "%d:%d" % (height, index), "9:9", "01:0", "00:0"]
        edicts = []
        for _ in range(rnd.randint(1, 4)):
            ed = [rnd.choice(ids), amount(), rnd.randint(0, n_out - 1)]
            edicts.append(ed if rnd.random() < 0.5 else {"id": ed[0], "amount": ed[1], "output": ed[2]})
        stone["edicts"] = edicts
    if rnd.random() < 0.4: stone["pointer"] = rnd.randint(0, n_out + 1)
    return stone

blocks = []
for b in range(int(sys.argv[2]) if len(sys.argv) > 2 else 45):
    height = GENESIS + b
    txs = []
    def add(vin, vout, coinbase=False):
        raw, txid = serialize(vin, vout, struct.pack("<I", height) + b"cb" if coinbase else None)
        v = verbose(txid, vin, vout, coinbase); v["hex"] = raw; txs.append(v)
        for n in range(len(vout)): spendable.append((txid, n))
        return txid
    cb_out = [(625000000, rnd.choice(ADDRS)[1])]
    if rnd.random() < 0.7: cb_out.append((0, op_return(b"\xaa\x21\xa9\xed" + bytes(32))))
    add([("00" * 32, 0xffffffff)], cb_out, coinbase=True)
    for index in range(1, rnd.randint(2, 9)):
        vin = []
        for _ in range(rnd.choice([0, 1, 1, 1, 2, 3])):
            if spendable: vin.append(spendable.pop(rnd.randrange(len(spendable)) if rnd.random() < 0.6 else -1))
        if not vin or rnd.random() < 0.5: vin.insert(rnd.randint(0, len(vin)), fund())
        n_plain = rnd.randint(1, 4)
        vout = []
        for _ in range(n_plain):
            c = rnd.random()
            vout.append((rnd.choice([0, 330, 546, 1000, 54600]), P2PK if c < 0.07 else rnd.choice(ADDRS)[1]))
        c = rnd.random()
        if c < 0.82:
            n_out = len(vout) + 1
            pay = []
            stone = make_stone(height, index, n_out, pay)
            # payments replace plain outputs so the output count the stone was built for holds
            for i, p in enumerate(pay[: len(vout)]): vout[i] = p
            vout.insert(rnd.randint(0, len(vout)), (0, op_return(stone)))
            if rnd.random() < 0.05: vout.append((0, op_return(b"second op_return")))   # a later OP_RETURN is just a burn target
        add(vin, vout)
    blocks.append({"height": height, "hash": "00", "tx": txs})
json.dump({"blocks": blocks, "funding": funding}, sys.stdout)
