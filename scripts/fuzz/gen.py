#!/usr/bin/env python3
"""Corpus for the decoder differential test: "scriptHex\tnOutputs" lines.

Starts from valid stones and swaps every field, in turn, for each value in a
pool of edge cases; then adds raw-text and script-level mutations.
"""
import itertools, json, random, sys
random.seed(int(sys.argv[1]) if len(sys.argv) > 1 else 1)

def push(data: bytes) -> bytes:
    n = len(data)
    if n < 0x4c: return bytes([n]) + data
    if n < 0x100: return b'\x4c' + bytes([n]) + data
    if n < 0x10000: return b'\x4d' + n.to_bytes(2, 'little') + data
    return b'\x4e' + n.to_bytes(4, 'little') + data

def script(text, outputs=3):
    data = text if isinstance(text, bytes) else text.encode('utf-8', 'surrogatepass')
    return (b'\x6a' + push(data)).hex() + '\t' + str(outputs)

class Raw(str): pass          # literal JSON text
def enc(v):
    if isinstance(v, Raw): return str(v)
    if isinstance(v, dict): return '{' + ','.join(json.dumps(k) + ':' + enc(x) for k, x in v.items()) + '}'
    if isinstance(v, list): return '[' + ','.join(enc(x) for x in v) + ']'
    return json.dumps(v, ensure_ascii=False)

A = ["bc1qvn6ecmzd42ksa252tntu9yw358yhujcznq9zxs", "bc1p4lx6cglvzxu5wnylfp2kg9aevlf477eg2vrq6wreyuzcznur5kaq7unfr4"]
ADDR = A + ["BC1QVN6ECMZD42KSA252TNTU9YW358YHUJCZNQ9ZXS", " " + A[0] + "\n", "\u00a0" + A[0] + "\u2028", A[0][:-1] + "t", "Bc1qvn6ecmzd42ksa252tntu9yw358yhujcznq9zxs",
  "1FWQiwK27EnGXb6BiBMRLJvunJQZZPMcGd", "3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy", "mipcBbFg9gMiCh81Kj8tqqdgoZub1ZJRfn", "2MzQwSSnBHWHqSAqtTVQ6v47XtaisrJa1Vc",
  "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx", "bcrt1pxya87gu5jnde0x72hp2l84tur62jl7yhkwnf7yc2hwgk2rnx9t2q6natl2", "bc1pfeessrawgf",
  "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4", "bc1qrp33g0q5c5txsp9arysrx4k6zdkfs4nce4xj0gdcccefvpysxf3qccfmv3",
  "bc1zw508d6qejxtdg4y5r3zarvaryvaxxpcs", "bc1pw508d6qejxtdg4y5r3zarvary0c5xw7kw508d6qejxtdg4y5r3zarvary0c5xw7kt5nd6y",
  "bc1p0xlxvlhemja6c4dqv22uapctqupfhlxm9h8z3k2e72q4k9hcz7vqzk5jj0", "bc1pqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqpqqenm", "bc1sw50qgdz25j", "", "x", "1", 5, None, [A[0]], {"a": A[0]}]
AMT = ["0", "1", "100", "", " ", " 7 ", "\n8", "+5", "-0", "-1", "0x1F", "0X1f", "0b11", "0o17", "0x", "007", "1e3", "1.0", "1_0", "1n", "abc", "Infinity",
  "340282366920938463463374607431768211455", "340282366920938463463374607431768211456", "0x" + "f" * 32, "0x1" + "0" * 32, "\u00a05\u3000", 5, 0, None, True, [], ["5"], {}]
NUM = [0, 1, 2, 3, 18, 19, 255, 256, 4294967295, 4294967296, -1, 1.5, Raw("-0"), Raw("1e1"), Raw("1.0"), Raw("1e400"), Raw("0.0"), Raw("2.5e1"), Raw("4294967295.0"), "1", "", None, True, False, [], [1], {}]
SAT = NUM + ["970", " 30 ", "1e3", "0x10", "1.0", "5.", ".5e1", "-0", "+7", "Infinity", "2100000000000000", "2100000000000001", "9007199254740993", "abc", "0b11", "0o7", "1,0", 2100000000000000, 2100000000000001, Raw("2100000000000000.4")]
IDS = ["0:0", "1:0", "898778:1", "0:1", "00:0", "0:00", "00:1", "007:01", "1:", ":1", "1:2:3", "1:2\n", " 1:2", "a:1", "4294967295:4294967295", "4294967296:0", "0:4294967296",
  "9" * 30 + ":1", "1:" + "9" * 400, "1:0x1", "１:２", "", 5, None, ["1:0"]]
SYM = ["x", "🌮", "ɣ", "", "xy", "🌮🌮", "\u0000", Raw('"\\u0000"'), Raw('"\\ud83c"'), Raw('"\\ud83c\\udf2e"'), Raw('"\\udf2e\\ud83c"'), "e\u0301", "👨‍👩‍👧", " ", 5, None]
NAME = ["a", "taco", "a-b", "-", "0", "a" * 15, "a" * 16, "", "A", "a b", "a_b", "é", "a\n", "taco\u0000", 5, None, ["a"]]
PAIR = [[None, None], [0, None], [None, 0], [1, 2], [4294967295, 4294967295], [4294967296, 0], [-1, 0], [1.5, 0], [None], [None, None, None], [], None, "x", {"0": 1}, [Raw("1e3"), Raw("-0")], ["1", None]]
BOOL = [True, False, None, 0, 1, "true", [], {}]
P = ["mezcal", "https://mezcal.sh", "https://t.me/mezcalbtc", "mezcals", "Mezcal", "", " mezcal", 5, None, ["mezcal"]]
MISSING = object()

def terms(): return {"price": [{"amount": 970, "pay_to": A[1]}, {"amount": "30", "pay_to": A[0]}], "amount": "100", "cap": "21000", "height": [None, None], "offset": [None, None]}
def base():
    return {"p": "mezcal", "edicts": [{"id": "1:0", "amount": "5", "output": 1}, ["898778:1", "7", 0]],
            "etching": {"divisibility": 8, "premine": "0", "mezcal": "taco", "symbol": "🌮", "terms": terms(), "turbo": True}, "mint": "1:0", "pointer": 1}

def set_path(obj, path, value):
    for k in path[:-1]: obj = obj[k]
    if value is MISSING:
        if isinstance(obj, dict): obj.pop(path[-1], None)
        else: del obj[path[-1]]
    else:
        if isinstance(obj, list) and path[-1] == len(obj): obj.append(value)
        else: obj[path[-1]] = value

FIELDS = [
  (["p"], P), (["mint"], IDS), (["pointer"], NUM),
  (["edicts"], [None, [], {}, "x", 5, [[]], [{}], [None], [5], [["1:0", "1"]], [["1:0", "1", 0, 0]], [{"id": "1:0", "amount": "1"}], [{"id": "1:0", "amount": "1", "output": 0, "extra": 1}]]),
  (["edicts", 0, "id"], IDS), (["edicts", 0, "amount"], AMT), (["edicts", 0, "output"], NUM),
  (["edicts", 1, 0], IDS), (["edicts", 1, 1], AMT), (["edicts", 1, 2], NUM),
  (["etching"], [None, [], "x", 5, {}]),
  (["etching", "divisibility"], NUM), (["etching", "premine"], AMT), (["etching", "mezcal"], NAME), (["etching", "symbol"], SYM), (["etching", "turbo"], BOOL),
  (["etching", "terms"], [None, {}, [], "x", 5, False]),
  (["etching", "terms", "amount"], AMT), (["etching", "terms", "cap"], AMT), (["etching", "terms", "height"], PAIR), (["etching", "terms", "offset"], PAIR),
  (["etching", "terms", "price"], [None, [], {}, "x", 5, [None], ["x"], [[]], {"amount": 1, "pay_to": A[0]}, {"amount": 1}, [{"amount": 1, "pay_to": A[0], "extra": 1}], [{"amount": 0, "pay_to": A[0]}]]),
  (["etching", "terms", "price", 0, "amount"], SAT), (["etching", "terms", "price", 0, "pay_to"], ADDR),
]
out = []
out.append(script(enc(base())))
for path, pool in FIELDS:
    for value in list(pool) + [MISSING]:
        for outputs in (1, 2, 3):
            doc = base(); set_path(doc, path, value); out.append(script(enc(doc), outputs))
# extra / unknown keys at every object level
for path in ([], ["etching"], ["etching", "terms"], ["etching", "terms", "price", 0], ["edicts", 0]):
    for key in ("x", "__proto__", "constructor", "toString", "cenotaph", "issues"):
        doc = base(); set_path(doc, path + [key], 1); out.append(script(enc(doc)))
# minimal stones and random pairwise combinations
for p in P:
    out.append(script(enc({"p": p})))
for _ in range(6000):
    doc = base()
    for path, pool in random.sample(FIELDS, random.randint(1, 4)):
        try: set_path(doc, path, random.choice(list(pool) + [MISSING]))
        except (KeyError, IndexError, TypeError): pass
    if random.random() < 0.3:
        for k in random.sample(["edicts", "etching", "mint", "pointer"], random.randint(1, 3)): doc.pop(k, None)
    out.append(script(enc(doc), random.choice((1, 2, 3, 4))))
# raw text: JSON grammar corners
good = enc({"p": "mezcal", "mint": "1:0"})
RAWS = ["", " ", "null", "true", "false", "0", "-0", "1", "01", "1.", ".5", "+1", "1e5", "1E+5", "1e", "-", "--1", "123456789012345678901234567890", '"x"', "'x'", "[]", "{}", "[1,]", "{,}", '{"a":1,}', '{"a"}', '{"a":}', "[1 2]",
  " " + good + " ", "\t\n\r" + good, "\ufeff" + good, good + "x", good + good, good + "\u00a0", good[:-1], "\u000b" + good, good.replace('"mint"', '"mint" '), good.replace(":", " : "),
  '{"p":"mezcal","p":"nope"}', '{"p":"nope","p":"mezcal"}', '{"p":"mezcal","mint":"9:9","mint":"1:0"}', '{"p":"mez\\u0063al"}', '{"p":"mezcal\\u0000"}', '{"\\u0070":"mezcal"}', '{"p":"mezcal","mint":"1\\u003a0"}',
  '{"p":"mezcal","mint":"1:0"}\n', '{"p":"mezcal","pointer":1e0}', '{"p":"mezcal","pointer":0.1e1}', '{"p":"mezcal","pointer":10e-1}', '{"p":"mezcal","pointer":1E0}', '{"p":"mezcal","pointer":4294967295.0000001}',
  '{"p":"mezcal","pointer":4294967295.00000000000001}', '{"p":"mezcal","pointer":-0.0}', '{"p":"mezcal","pointer":1e-400}', '{"p":"mezcal","x":' + "[" * 3000 + "]" * 3000 + '}', "[" * 5000 + "]" * 5000, "[" * 5000,
  '{"p":"mezcal","edicts":[' + ",".join('["1:0","1",0]' for _ in range(300)) + ']}', '"\\ud800"', '"\\ud800\\ud800"', '"\\x41"', '"\\u12"', '"\\u12G4"', '"a\tb"', '"a\\tb"', '"\u2028"', '{"p":"mezcal",}', "nul", "nulll", "True"]
for r in RAWS:
    for outputs in (1, 3): out.append(script(r, outputs))
# invalid UTF-8 inside otherwise valid stones
gb = good.encode()
for bad in (b'\xff', b'\xc3', b'\xe2\x82', b'\xf0\x9f\x8c', b'\xed\xa0\x80', b'\xc0\x80', b'\xf8\x88\x80\x80\x80'):
    out.append(script(gb + bad)); out.append(script(bad + gb)); out.append(script(gb.replace(b'mint', b'mi' + bad + b'nt')))
    sym = enc(base()).encode().replace('🌮'.encode(), bad); out.append(script(sym))
# script-level forms of one valid payload
payload = gb
forms = [b'\x6a' + push(payload), b'\x6a\x4c' + bytes([len(payload)]) + payload, b'\x6a\x4d' + len(payload).to_bytes(2, 'little') + payload, b'\x6a\x4e' + len(payload).to_bytes(4, 'little') + payload,
  b'\x6a' + push(payload[:10]) + push(payload[10:]), b'\x6a\x5d' + push(payload), b'\x6a\x00' + push(payload), b'\x6a' + push(payload) + b'\x51', b'\x6a\x01\x05' + push(payload), b'\x6a\x01\x81' + push(payload),
  b'\x6a\x01\x11' + push(payload), b'\x6a' + push(payload) + b'\x05ab', b'\x6a' + push(payload) + b'\x4c', b'\x6a' + push(payload) + b'\x4d\x01', b'\x6a' + push(payload) + b'\x4e\x01\x00\x00', b'\x6a', b'\x6a\x00', b'\x6a\x4c\x00',
  b'\x6a\x6a' + push(payload), b'\x6a' + push(payload) + b'\x6a' + push(b'x'), b'\x6a\x01{' + push(payload[1:]), b'\x6a\x01\x31', b'\x6a\x01\x05', b'\x6a\x02\x31\x32', b'\x6a\x4f' + push(payload), b'\x6a\xff' + push(payload)]
for f in forms:
    for outputs in (1, 3): out.append(f.hex() + '\t' + str(outputs))
# random byte soup behind OP_RETURN
for _ in range(3000):
    n = random.randint(0, 40); out.append((b'\x6a' + bytes(random.getrandbits(8) for _ in range(n))).hex() + '\t' + str(random.randint(1, 4)))
for _ in range(2000):
    chars = '0123456789{}[]":,.-+eE tfnul\\ \n'
    out.append(script(''.join(random.choice(chars) for _ in range(random.randint(1, 12))), 2))
sys.stdout.write('\n'.join(out) + '\n')
