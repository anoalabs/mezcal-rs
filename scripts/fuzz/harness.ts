// Differential harness: runs the canonical decipher() over "scriptHex\tnOutputs" lines.
import { decipher } from "@/lib/mezcalstone";
import * as readline from "node:readline";
const origErr = console.error; console.error = () => {}; console.warn = () => {};
const canonU32 = (s: string) => /^(0|[1-9]\d*)$/.test(s) && Number(s) <= 0xffffffff;
const normId = (id: string) => { if (id === "0:0") return "self"; const [a, b] = id.split(":"); return canonU32(a) && canonU32(b) ? `${a}:${b}` : "unmatchable"; };
const rl = readline.createInterface({ input: process.stdin, terminal: false });
rl.on("line", (line) => {
  const [hex, nStr] = line.split("\t"); const n = Number(nStr);
  const vout: any[] = [{ n: 0, value: 0, scriptPubKey: { type: "nulldata", asm: "OP_RETURN", hex } }];
  for (let i = 1; i < n; i++) vout.push({ n: i, value: 0, scriptPubKey: { type: "witness_v0_keyhash", asm: "0 00", hex: "0014" + "00".repeat(20), address: "x" } });
  let out: string;
  try {
    const r: any = decipher({ vout, vin: [] } as any);
    if (r.cenotaph) out = r.issues ? "C1" : "C0";
    else {
      const o: any = {};
      if (r.edicts) o.edicts = r.edicts.map((e: any) => [normId(e.id), e.amount.toString(), e.output]);
      if (r.etching) { const e = r.etching; const t = e.terms;
        o.etching = { d: e.divisibility, premine: e.premine.toString(), name: e.mezcal, symbol: Buffer.from(e.symbol).toString("hex"), turbo: e.turbo,
          terms: t === null ? null : { price: t.price === undefined ? null : t.price.map((p: any) => [String(p.amount), p.pay_to]), amount: t.amount.toString(), cap: t.cap == null ? null : t.cap.toString(), height: t.height, offset: t.offset } }; }
      if (r.mint !== undefined) o.mint = r.mint;
      if (r.pointer !== undefined) o.pointer = r.pointer;
      out = "S " + JSON.stringify(o);
    }
  } catch (e: any) { out = "THROW " + String(e.message).slice(0, 60); }
  process.stdout.write(out + "\n");
});
