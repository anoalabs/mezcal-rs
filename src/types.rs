//! Row types and key layout of the index.
//!
//! One RocksDB keyspace, one leading byte per table. Values are borsh.
//!
//! | prefix | key                         | value                         |
//! |--------|-----------------------------|-------------------------------|
//! | `M`    | name                        | meta (height, counters)       |
//! | `H`    | height                      | block hash                    |
//! | `U`    | height                      | undo journal of that block    |
//! | `a`    | address string              | `AddressRow`                  |
//! | `A`    | address id                  | address string                |
//! | `t`    | txid                        | `TxRow`                       |
//! | `m`    | mezcal id                   | `MezcalEntry`                 |
//! | `n`    | mezcal name                 | mezcal id                     |
//! | `q`    | mezcal sequence number      | mezcal id                     |
//! | `o`    | outpoint                    | `UtxoRow` (unspent)           |
//! | `s`    | outpoint                    | `UtxoRow` (spent)             |
//! | `x`    | address id, outpoint        | - (every utxo of an address)  |
//! | `b`    | address id, mezcal id       | balance (kept when it hits 0) |
//! | `e`    | event id                    | `EventRow`                    |
//! | `L`    | txid                        | processing log (text)         |

use borsh::{BorshDeserialize, BorshSerialize};
use ethnum::U256;
use std::fmt;

/// Address ids of the three sentinels every index starts with.
pub const ADDR_COINBASE: u32 = 1;
pub const ADDR_OP_RETURN: u32 = 2;
pub const ADDR_UNKNOWN: u32 = 3;
pub const SENTINEL_ADDRESSES: [&str; 3] = ["COINBASE", "OP_RETURN", "UNKNOWN"];

pub const EVENT_ETCH: u8 = 0;
pub const EVENT_MINT: u8 = 1;
pub const EVENT_TRANSFER: u8 = 2;
pub const EVENT_BURN: u8 = 3;

/// A mezcal's protocol id, `block:tx`.
#[derive(
    BorshSerialize,
    BorshDeserialize,
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
)]
pub struct MezcalId {
    pub block: u32,
    pub tx: u32,
}

impl MezcalId {
    /// The genesis mezcal lives at 1:0 whatever block it was etched in.
    pub const GENESIS: MezcalId = MezcalId { block: 1, tx: 0 };

    pub fn to_bytes(self) -> [u8; 8] {
        let mut out = [0u8; 8];
        out[..4].copy_from_slice(&self.block.to_be_bytes());
        out[4..].copy_from_slice(&self.tx.to_be_bytes());
        out
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        Some(Self {
            block: u32::from_be_bytes(b.get(..4)?.try_into().ok()?),
            tx: u32::from_be_bytes(b.get(4..8)?.try_into().ok()?),
        })
    }

    pub fn parse(s: &str) -> Option<Self> {
        let (block, tx) = s.split_once(':')?;
        let canonical = |x: &str| {
            (!x.is_empty()
                && (x == "0" || !x.starts_with('0'))
                && x.bytes().all(|c| c.is_ascii_digit()))
            .then(|| x.parse::<u32>().ok())
            .flatten()
        };
        Some(Self { block: canonical(block)?, tx: canonical(tx)? })
    }
}

impl fmt::Display for MezcalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.block, self.tx)
    }
}

/// A mezcal quantity.
///
/// Amounts in a mezcalstone are u128, but nothing caps what they add up to:
/// the canonical indexer does its arithmetic in unbounded bigints and stores
/// unbounded decimals, so a supply (and a balance merged from several outputs)
/// can pass u128. 256 bits is out of reach of any real chain history.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Amount(pub U256);

impl Amount {
    pub const ZERO: Amount = Amount(U256::ZERO);

    #[inline]
    pub fn is_zero(self) -> bool {
        self.0 == U256::ZERO
    }

    #[inline]
    pub fn add(self, other: Amount) -> Amount {
        Amount(self.0.checked_add(other.0).expect("mezcal amount overflowed 256 bits"))
    }

    #[inline]
    pub fn checked_sub(self, other: Amount) -> Option<Amount> {
        self.0.checked_sub(other.0).map(Amount)
    }
}

impl From<u128> for Amount {
    fn from(v: u128) -> Self {
        Amount(U256::from(v))
    }
}

impl From<u64> for Amount {
    fn from(v: u64) -> Self {
        Amount(U256::from(v))
    }
}

impl fmt::Display for Amount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl fmt::Debug for Amount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl BorshSerialize for Amount {
    fn serialize<W: std::io::Write>(&self, w: &mut W) -> std::io::Result<()> {
        // Most amounts fit in 16 bytes; a length byte keeps the common row small.
        let bytes = self.0.to_le_bytes();
        let len = 32 - bytes.iter().rev().take_while(|b| **b == 0).count();
        w.write_all(&[len as u8])?;
        w.write_all(&bytes[..len])
    }
}

impl BorshDeserialize for Amount {
    fn deserialize_reader<R: std::io::Read>(r: &mut R) -> std::io::Result<Self> {
        let mut len = [0u8; 1];
        r.read_exact(&mut len)?;
        let len = len[0] as usize;
        if len > 32 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "amount too long"));
        }
        let mut bytes = [0u8; 32];
        r.read_exact(&mut bytes[..len])?;
        Ok(Amount(U256::from_le_bytes(bytes)))
    }
}

#[derive(BorshSerialize, BorshDeserialize, Clone, Debug, PartialEq, Eq)]
pub struct PriceTermRow {
    pub amount: u64,
    pub pay_to: String,
}

#[derive(BorshSerialize, BorshDeserialize, Clone, Debug, PartialEq, Eq)]
pub struct MezcalEntry {
    /// Etching order, starting at 1 (the row id of the canonical table).
    pub seq: u32,
    pub id: MezcalId,
    pub block: u32,
    pub name: String,
    pub symbol: String,
    pub decimals: u8,
    pub premine: Amount,
    pub total_supply: Amount,
    pub mints: u64,
    pub burnt_amount: Amount,
    pub price: Option<Vec<PriceTermRow>>,
    pub mint_cap: Option<u128>,
    pub mint_amount: Option<u128>,
    pub mint_start: Option<u32>,
    pub mint_end: Option<u32>,
    pub mint_offset_start: Option<u32>,
    pub mint_offset_end: Option<u32>,
    pub unmintable: bool,
    pub turbo: bool,
    pub etch_txid: [u8; 32],
    pub deployer: u32,
}

#[derive(BorshSerialize, BorshDeserialize, Clone, Debug, PartialEq, Eq)]
pub struct UtxoRow {
    /// Creation order across the whole index, starting at 1.
    pub seq: u64,
    pub address: u32,
    pub value_sats: u64,
    pub block: u32,
    /// Non-zero balances, in the order they were allocated.
    pub balances: Vec<(MezcalId, Amount)>,
    /// Block and transaction that spent it.
    pub spent: Option<(u32, [u8; 32])>,
}

#[derive(BorshSerialize, BorshDeserialize, Clone, Debug, PartialEq, Eq)]
pub struct EventRow {
    pub kind: u8,
    pub block: u32,
    pub txid: [u8; 32],
    pub mezcal: MezcalId,
    pub amount: Amount,
    pub from: u32,
    pub to: u32,
}

#[derive(BorshSerialize, BorshDeserialize, Clone, Debug, PartialEq, Eq)]
pub struct AddressRow {
    pub id: u32,
    pub block: u32,
}

/// A transaction the indexer processed (not merely saw).
#[derive(BorshSerialize, BorshDeserialize, Clone, Debug, PartialEq, Eq)]
pub struct TxRow {
    pub block: u32,
    /// Address of the first mezcal-bearing output it created, 0 for none.
    /// Sender attribution of later transactions reads this (see `index::sender`).
    pub first_utxo_address: u32,
}

#[derive(BorshSerialize, BorshDeserialize, Clone, Debug, PartialEq, Eq)]
pub struct Counters {
    pub next_address: u32,
    pub next_event: u64,
    pub next_mezcal: u32,
    pub next_utxo: u64,
}

impl Default for Counters {
    fn default() -> Self {
        Self { next_address: 1, next_event: 1, next_mezcal: 1, next_utxo: 1 }
    }
}

/// Txid bytes in the order they are displayed (big-endian hex), so keys sort
/// and print the way explorers show them.
pub fn txid_bytes(txid: &bitcoin::Txid) -> [u8; 32] {
    use bitcoin::hashes::Hash;
    let mut b = txid.to_byte_array();
    b.reverse();
    b
}

pub mod key {
    use super::MezcalId;

    pub const META_HEIGHT: &[u8] = b"Mheight";
    pub const META_COUNTERS: &[u8] = b"Mcounters";
    /// Unix milliseconds of the first and of the latest commit.
    pub const META_CREATED: &[u8] = b"Mcreated";
    pub const META_UPDATED: &[u8] = b"Mupdated";

    pub const UTXO: u8 = b'o';
    pub const SPENT: u8 = b's';
    pub const ADDRESS_UTXO: u8 = b'x';
    pub const MEZCAL: u8 = b'm';
    pub const MEZCAL_SEQ: u8 = b'q';
    pub const BALANCE: u8 = b'b';
    pub const EVENT: u8 = b'e';
    pub const TX: u8 = b't';
    pub const ADDRESS: u8 = b'a';
    pub const ADDRESS_ID: u8 = b'A';

    fn cat(prefix: u8, parts: &[&[u8]]) -> Vec<u8> {
        let mut k = Vec::with_capacity(1 + parts.iter().map(|p| p.len()).sum::<usize>());
        k.push(prefix);
        for p in parts {
            k.extend_from_slice(p);
        }
        k
    }

    pub fn block_hash(height: u32) -> Vec<u8> {
        cat(b'H', &[&height.to_be_bytes()])
    }
    pub fn undo(height: u32) -> Vec<u8> {
        cat(b'U', &[&height.to_be_bytes()])
    }
    pub fn address(addr: &str) -> Vec<u8> {
        cat(ADDRESS, &[addr.as_bytes()])
    }
    pub fn address_id(id: u32) -> Vec<u8> {
        cat(ADDRESS_ID, &[&id.to_be_bytes()])
    }
    pub fn tx(txid: &[u8; 32]) -> Vec<u8> {
        cat(TX, &[txid])
    }
    pub fn mezcal(id: MezcalId) -> Vec<u8> {
        cat(MEZCAL, &[&id.to_bytes()])
    }
    pub fn mezcal_name(name: &str) -> Vec<u8> {
        cat(b'n', &[name.as_bytes()])
    }
    pub fn mezcal_seq(seq: u32) -> Vec<u8> {
        cat(MEZCAL_SEQ, &[&seq.to_be_bytes()])
    }
    pub fn utxo(txid: &[u8; 32], vout: u32) -> Vec<u8> {
        cat(UTXO, &[txid, &vout.to_be_bytes()])
    }
    pub fn spent(txid: &[u8; 32], vout: u32) -> Vec<u8> {
        cat(SPENT, &[txid, &vout.to_be_bytes()])
    }
    pub fn address_utxo(address: u32, txid: &[u8; 32], vout: u32) -> Vec<u8> {
        cat(ADDRESS_UTXO, &[&address.to_be_bytes(), txid, &vout.to_be_bytes()])
    }
    pub fn balance(address: u32, id: MezcalId) -> Vec<u8> {
        cat(BALANCE, &[&address.to_be_bytes(), &id.to_bytes()])
    }
    pub fn log(txid: &[u8; 32]) -> Vec<u8> {
        cat(b'L', &[txid])
    }
    pub fn event(id: u64) -> Vec<u8> {
        cat(EVENT, &[&id.to_be_bytes()])
    }

    /// `(txid, vout)` out of an `o`/`s` key.
    pub fn split_outpoint(k: &[u8]) -> ([u8; 32], u32) {
        let mut txid = [0u8; 32];
        txid.copy_from_slice(&k[1..33]);
        (txid, u32::from_be_bytes(k[33..37].try_into().unwrap()))
    }
}
