// Differential harness for the state machine: runs synthetic blocks through the
// canonical processBlock() and prints the resulting index, normalised.
//
// The canonical storage layer is Postgres-backed; this shim keeps its in-memory
// half (the part processBlock actually talks to) and never commits, so the whole
// run is one canonical "batch". Row logic below is storage.ts with the database
// calls removed.
import { processBlock } from "@/lib/indexer";
import { getMezcalstonesFromBlock, populateResultsWithPrevoutData } from "@/lib/mezcalutils";
import * as fs from "node:fs";

const BUILD_FIELDS: any = { Utxo: { utxo_index: ["transaction_id", "vout_index"] }, Balance: { balance_index: ["address_id", "mezcal_id"] } };
const BUILD_GROUPS: any = { Utxo_balance: ["utxo_id"], Utxo: ["transaction_id"] };
const PK: any = { Address: "address", Transaction: "hash", Mezcal: "mezcal_protocol_id", Balance: "balance_index", Utxo: "utxo_index", Utxo_balance: "id", Event: "id" };
const REFS: any = { Mezcal: ["name", "id"], Address: ["id"], Transaction: ["id"] };

function shimStorage() {
  const local: any = {}, references: any = {}, groups: any = {}, auto: any = {};
  for (const k of Object.keys(PK)) local[k] = {};
  for (const [m, f] of Object.entries(REFS) as any) { references[m] = {}; for (const x of f) references[m][x] = {}; }
  for (const [m, f] of Object.entries(BUILD_GROUPS) as any) { groups[m] = {}; for (const x of f) groups[m][x] = {}; }
  const addRowToGroups = (model: string, row: any) => { const cfg = BUILD_GROUPS[model]; if (!cfg) return; for (const f of cfg) (groups[model][f][String(row[f])] ??= []).push(row); };
  const updateReferences = (model: string, row: any) => { const rf = REFS[model]; if (!rf) return; for (const f of rf) references[model][f][String(row[f])] = row; };
  const buildIndexes = (row: any, model: string) => { const cfg = BUILD_FIELDS[model]; if (!cfg) return row; for (const [flag, comps] of Object.entries(cfg) as any) row[flag] = comps.map((c: string) => row[c]).join(":"); return row; };
  const find = (model: string, key: string) => { if (local[model][key]) return local[model][key]; const [value, field] = key.split("@REF@"); if (!field) return null; return references[model]?.[field]?.[value] ?? null; };
  const updateAttribute = (model: string, key: any, attr: string, val: any) => { const row = find(model, String(key)); if (!row) return null; row[attr] = val; updateReferences(model, row); addRowToGroups(model, row); return row; };
  const findOne = (model: string, value: string, attribute?: string) => (attribute ? Object.values(local[model]).find((r: any) => r[attribute] === value) : find(model, value)) ?? null;
  const fetchGroupLocally = (model: string, groupKey: string, value: any) => groups[model]?.[groupKey]?.[value] ?? [];
  const findManyInFilter = (model: string, filters: any[]) => (!filters.length ? [] : filters.map((k) => find(model, k)).filter(Boolean));
  const create = (model: string, data: any) => { auto[model] = (auto[model] ?? 0) + 1; const row = buildIndexes({ id: auto[model], ...data }, model); local[model][row[PK[model]]] = row; updateReferences(model, row); addRowToGroups(model, row); return row; };
  const findOrCreate = (model: string, key: string, defaults: any) => findOne(model, key) ?? create(model, defaults);
  const loadManyIntoMemory = async () => [];
  return { local, references, db: {}, updateAttribute, findManyInFilter, findOne, findOrCreate, create, loadManyIntoMemory, fetchGroupLocally, clear: () => {}, commitChanges: async () => {} } as any;
}

(async () => {
  const input = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
  console.error = () => {}; console.warn = () => {};
  const realLog = console.log; console.log = () => {};
  const storage = shimStorage();
  const G = 898750;
  for (const a of ["COINBASE", "OP_RETURN", "UNKNOWN"]) storage.findOrCreate("Address", a, { address: a, block: G });
  // What the node would answer for getrawtransaction: funding transactions and the chain itself.
  const funding: Record<string, any> = { ...input.funding };
  for (const block of input.blocks) for (const tx of block.tx) funding[tx.txid] = tx;
  const callRpc: any = async (method: string, params: any[]) => { if (method === "getrawtransaction") return funding[params[0]]; throw new Error("unexpected rpc " + method); };
  let crashed: string | null = null;
  for (const block of input.blocks) {
    try {
      const txs = getMezcalstonesFromBlock(block);
      const [hydrated] = await populateResultsWithPrevoutData([txs], callRpc, storage);
      processBlock({ blockHeight: block.height, blockData: hydrated as any }, { callRpc } as any, storage, false);
    } catch (e: any) { crashed = `block ${block.height}: ${String(e && e.message)}`; break; }
  }
  const L = storage.local;
  const addrById: any = {}; for (const a of Object.values(L.Address) as any[]) addrById[a.id] = a.address;
  const txById: any = {}; for (const t of Object.values(L.Transaction) as any[]) txById[t.id] = t.hash;
  const mezById: any = {}; for (const m of Object.values(L.Mezcal) as any[]) mezById[m.id] = m.mezcal_protocol_id;
  const S = (v: any) => (v === null || v === undefined ? null : String(v));
  const out: any = { crashed };
  out.addresses = (Object.values(L.Address) as any[]).sort((a, b) => a.id - b.id).map((a) => a.address);
  out.mezcals = (Object.values(L.Mezcal) as any[]).sort((a, b) => a.id - b.id).map((m) => ({ id: m.mezcal_protocol_id, block: m.block, name: m.name, symbol: Buffer.from(m.symbol).toString("hex"), decimals: m.decimals,
    total_supply: S(m.total_supply), premine: S(m.premine), mints: S(m.mints), burnt: S(m.burnt_amount), price: m.price == null ? null : m.price.map((p: any) => [String(p.amount), p.pay_to]),
    cap: S(m.mint_cap), amount: S(m.mint_amount), start: m.mint_start ?? null, end: m.mint_end ?? null, ostart: m.mint_offset_start ?? null, oend: m.mint_offset_end ?? null, unmintable: m.unmintable,
    etch_tx: txById[m.etch_transaction_id], deployer: addrById[m.deployer_address_id] }));
  const balByUtxo: any = {}; for (const b of Object.values(L.Utxo_balance) as any[]) (balByUtxo[b.utxo_id] ??= []).push(`${mezById[b.mezcal_id]}=${String(b.balance)}`);
  out.utxos = (Object.values(L.Utxo) as any[]).map((u) => [txById[u.transaction_id], u.vout_index, addrById[u.address_id], String(u.value_sats), u.block, u.block_spent ?? null, u.transaction_spent_id ? txById[u.transaction_spent_id] : null, (balByUtxo[u.id] ?? []).sort().join(",")].join("|")).sort();
  out.balances = (Object.values(L.Balance) as any[]).filter((b) => BigInt(b.balance) !== 0n).map((b) => `${addrById[b.address_id]}|${mezById[b.mezcal_id]}|${String(b.balance)}`).sort();
  const evs = (Object.values(L.Event) as any[]).sort((a, b) => a.id - b.id).map((e) => [txById[e.transaction_id], [e.type, mezById[e.mezcal_id], String(e.amount), addrById[e.from_address_id], addrById[e.to_address_id]].join("|")]);
  // events: transactions in order, lines of one transaction sorted
  out.events = []; let cur: string | null = null; let bucket: string[] = [];
  for (const [tx, line] of evs) { if (tx !== cur) { out.events.push(...bucket.sort()); bucket = []; cur = tx; } bucket.push(`${tx}|${line}`); }
  out.events.push(...bucket.sort());
  out.transactions = (Object.values(L.Transaction) as any[]).map((t) => t.hash).sort();
  realLog(JSON.stringify(out));
})();
