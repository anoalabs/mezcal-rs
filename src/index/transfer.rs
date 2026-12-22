//! Moving mezcals from a transaction's inputs to its outputs.
//!
//! Same shape as espo's rune transfer (`modules/runes/transfer.rs`): the
//! transaction's unallocated sheet is drained into per-output sheets, first by
//! edicts, then by routing whatever is left. The rules are mezcal's own, and
//! they differ from runes where the canonical indexer does:
//!
//! * a `pointer` of 0 is ignored (it is falsy upstream), and a pointer past the
//!   last output falls back to the default instead of burning;
//! * any output Core prints without an address counts as OP_RETURN: bare
//!   pubkey, bare multisig and nonstandard outputs burn what reaches them;
//! * an edict whose mezcal has nothing unallocated is skipped entirely.
//!
//! Sheets keep insertion order rather than id order: the order in which
//! mezcals reach an address is the order the transfer events are written in.

use crate::types::{Amount, MezcalId, ADDR_OP_RETURN};
use std::collections::BTreeMap;

/// A small insertion-ordered `mezcal -> amount` map. Transactions rarely move
/// more than a couple of mezcals, so a vector beats a tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MezcalSheet(Vec<(MezcalId, Amount)>);

impl MezcalSheet {
    pub fn get(&self, id: MezcalId) -> Option<Amount> {
        self.0.iter().find(|(k, _)| *k == id).map(|(_, v)| *v)
    }

    /// Adds `amount`, creating the entry (even for zero) if it is new.
    pub fn add(&mut self, id: MezcalId, amount: Amount) {
        match self.0.iter_mut().find(|(k, _)| *k == id) {
            Some((_, v)) => *v = v.add(amount),
            None => self.0.push((id, amount)),
        }
    }

    pub fn set(&mut self, id: MezcalId, amount: Amount) {
        match self.0.iter_mut().find(|(k, _)| *k == id) {
            Some((_, v)) => *v = amount,
            None => self.0.push((id, amount)),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (MezcalId, Amount)> + '_ {
        self.0.iter().copied()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn has_balance(&self) -> bool {
        self.0.iter().any(|(_, v)| !v.is_zero())
    }

    /// The non-zero entries, in order.
    pub fn non_zero(&self) -> Vec<(MezcalId, Amount)> {
        self.0.iter().filter(|(_, v)| !v.is_zero()).copied().collect()
    }
}

/// One transaction output as the transfer sees it.
#[derive(Clone, Debug)]
pub struct Output {
    /// Address id; `ADDR_OP_RETURN` for every output without an address.
    pub address: u32,
    pub sheet: MezcalSheet,
}

impl Output {
    #[inline]
    pub fn burns(&self) -> bool {
        self.address == ADDR_OP_RETURN
    }
}

/// Where the mezcals of one transaction went, aggregated per receiving
/// address. Iterated in ascending address id with burns last, which is the
/// order the canonical indexer emits its transfer and burn events in.
#[derive(Clone, Debug, Default)]
pub struct Transfers {
    pub by_address: BTreeMap<u32, MezcalSheet>,
    pub burned: MezcalSheet,
}

pub struct Allocation<'a> {
    pub unallocated: &'a mut MezcalSheet,
    pub outputs: &'a mut [Output],
    pub transfers: &'a mut Transfers,
}

pub trait MezcalstoneTransfer {
    fn apply_edict(&self, alloc: &mut Allocation, id: MezcalId, amount: u128, output: u32);
    fn route_leftovers(&self, alloc: &mut Allocation, pointer: Option<u32>);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TransferRules;

impl TransferRules {
    /// Move up to `amount` of `id` (all of it when `amount` is zero) to
    /// `output`. The output's sheet gains the entry even when nothing moves.
    fn allocate(alloc: &mut Allocation, output: usize, id: MezcalId, amount: Amount) {
        let unallocated = alloc.unallocated.get(id).unwrap_or(Amount::ZERO);
        let moved = if unallocated < amount || amount.is_zero() { unallocated } else { amount };
        alloc.unallocated.set(id, unallocated.checked_sub(moved).unwrap());
        let out = &mut alloc.outputs[output];
        out.sheet.add(id, moved);
        if moved.is_zero() {
            return;
        }
        if out.burns() {
            alloc.transfers.burned.add(id, moved);
        } else {
            alloc.transfers.by_address.entry(out.address).or_default().add(id, moved);
        }
    }
}

impl MezcalstoneTransfer for TransferRules {
    fn apply_edict(&self, alloc: &mut Allocation, id: MezcalId, amount: u128, output: u32) {
        match alloc.unallocated.get(id) {
            Some(balance) if !balance.is_zero() => {}
            _ => return,
        }
        let output = output as usize;
        if output > alloc.outputs.len() {
            return;
        }
        if output == alloc.outputs.len() {
            // The runes "every non-OP_RETURN output" form. The decoder turns
            // such a stone into a cenotaph before it gets here; the branch is
            // kept so the rule set is complete on its own.
            let destinations: Vec<usize> =
                (0..alloc.outputs.len()).filter(|i| !alloc.outputs[*i].burns()).collect();
            if destinations.is_empty() {
                return;
            }
            if amount == 0 {
                let balance = alloc.unallocated.get(id).unwrap().0;
                let n = ethnum::U256::from(destinations.len() as u64);
                let (each, remainder) = (balance / n, (balance % n).as_usize());
                for (i, vout) in destinations.into_iter().enumerate() {
                    let share = if i < remainder { each + 1 } else { each };
                    Self::allocate(alloc, vout, id, Amount(share));
                }
            } else {
                for vout in destinations {
                    Self::allocate(alloc, vout, id, Amount::from(amount));
                }
            }
            return;
        }
        Self::allocate(alloc, output, id, Amount::from(amount));
    }

    fn route_leftovers(&self, alloc: &mut Allocation, pointer: Option<u32>) {
        let first_spendable = alloc.outputs.iter().position(|o| !o.burns());
        let destination = match pointer {
            Some(p) if p != 0 && (p as usize) < alloc.outputs.len() => Some(p as usize),
            _ => first_spendable,
        }
        // Nothing but address-less outputs: the leftovers burn in the first.
        .or_else(|| alloc.outputs.iter().position(|o| o.burns()));
        let Some(destination) = destination else {
            return; // a transaction always has an output; nothing to route to otherwise
        };
        let leftovers: Vec<(MezcalId, Amount)> = alloc.unallocated.iter().collect();
        for (id, amount) in leftovers {
            Self::allocate(alloc, destination, id, amount);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: MezcalId = MezcalId { block: 1, tx: 0 };
    const B: MezcalId = MezcalId { block: 898778, tx: 1 };

    fn outputs(addresses: &[u32]) -> Vec<Output> {
        addresses
            .iter()
            .map(|a| Output { address: *a, sheet: MezcalSheet::default() })
            .collect()
    }

    fn sheet(items: &[(MezcalId, u128)]) -> MezcalSheet {
        let mut s = MezcalSheet::default();
        for (id, v) in items {
            s.add(*id, Amount::from(*v));
        }
        s
    }

    fn amount(s: &MezcalSheet, id: MezcalId) -> u128 {
        s.get(id).map(|a| a.0.as_u128()).unwrap_or(0)
    }

    #[test]
    fn edict_then_leftovers_to_first_spendable() {
        let mut unallocated = sheet(&[(A, 100), (B, 7)]);
        let mut outs = outputs(&[ADDR_OP_RETURN, 10, 11]);
        let mut transfers = Transfers::default();
        let mut alloc = Allocation {
            unallocated: &mut unallocated,
            outputs: &mut outs,
            transfers: &mut transfers,
        };
        let rules = TransferRules;
        rules.apply_edict(&mut alloc, A, 30, 2);
        rules.apply_edict(&mut alloc, A, 1000, 0); // clamps to what is left and burns it
        rules.route_leftovers(&mut alloc, None);
        assert_eq!(amount(&outs[2].sheet, A), 30);
        assert_eq!(amount(&outs[0].sheet, A), 70);
        assert_eq!(amount(&outs[1].sheet, B), 7);
        assert_eq!(amount(&transfers.burned, A), 70);
        assert_eq!(amount(&transfers.by_address[&11], A), 30);
        assert_eq!(amount(&transfers.by_address[&10], B), 7);
        // A was fully allocated: the default output still records a zero entry
        assert_eq!(outs[1].sheet.get(A), Some(Amount::ZERO));
        assert!(!transfers.by_address[&10].iter().any(|(id, _)| id == A));
    }

    #[test]
    fn pointer_quirks() {
        let run = |pointer: Option<u32>, addresses: &[u32]| {
            let mut unallocated = sheet(&[(A, 5)]);
            let mut outs = outputs(addresses);
            let mut transfers = Transfers::default();
            let mut alloc = Allocation {
                unallocated: &mut unallocated,
                outputs: &mut outs,
                transfers: &mut transfers,
            };
            TransferRules.route_leftovers(&mut alloc, pointer);
            outs.iter().position(|o| amount(&o.sheet, A) == 5).unwrap()
        };
        assert_eq!(run(Some(2), &[10, 11, 12]), 2);
        // pointer 0 is ignored: the first spendable output wins, even over output 0
        assert_eq!(run(Some(0), &[ADDR_OP_RETURN, 11]), 1);
        // out of range falls back instead of burning
        assert_eq!(run(Some(9), &[ADDR_OP_RETURN, 11]), 1);
        // a pointer may aim at an OP_RETURN
        assert_eq!(run(Some(1), &[10, ADDR_OP_RETURN]), 1);
        assert_eq!(run(None, &[ADDR_OP_RETURN]), 0);
    }

    #[test]
    fn edicts_for_absent_mezcals_are_skipped() {
        let mut unallocated = sheet(&[(A, 0)]);
        let mut outs = outputs(&[10]);
        let mut transfers = Transfers::default();
        let mut alloc = Allocation {
            unallocated: &mut unallocated,
            outputs: &mut outs,
            transfers: &mut transfers,
        };
        TransferRules.apply_edict(&mut alloc, A, 1, 0);
        TransferRules.apply_edict(&mut alloc, B, 1, 0);
        assert!(outs[0].sheet.is_empty());
    }
}
