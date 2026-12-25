//! The budget ledger (spec G2).
//!
//! A tree of accounts, one per run or sub-run. Every effect reserves its
//! worst-case cost before it runs; the reservation is all-or-nothing across
//! every dimension and every ancestor that limits that dimension. When the
//! effect completes, the reservation is replaced by the actual cost.
//!
//! **Carving.** When a sub-run sets a limit in some dimension, that whole
//! limit is reserved from its parent up front, and the sub-run's effects stop
//! at the sub-run. In dimensions the sub-run doesn't limit, its effects draw
//! directly on its ancestors.
//!
//! **Invariant**, checked by property tests after every operation: for every
//! account and every dimension it limits, `spent + reserved <= limit`.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

/// Amounts in each budget dimension. Money is in micro-dollars.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostVector {
    pub usd_micros: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub steps: u64,
}

/// The dimensions, in a fixed order.
pub const DIMENSIONS: [&str; 4] = ["usd_micros", "input_tokens", "output_tokens", "steps"];

impl CostVector {
    pub fn get(&self, dim: usize) -> u64 {
        match dim {
            0 => self.usd_micros,
            1 => self.input_tokens,
            2 => self.output_tokens,
            3 => self.steps,
            _ => unreachable!(),
        }
    }

    fn get_mut(&mut self, dim: usize) -> &mut u64 {
        match dim {
            0 => &mut self.usd_micros,
            1 => &mut self.input_tokens,
            2 => &mut self.output_tokens,
            3 => &mut self.steps,
            _ => unreachable!(),
        }
    }

    pub fn saturating_add(&self, other: &CostVector) -> CostVector {
        let mut out = *self;
        for d in 0..4 {
            *out.get_mut(d) = self.get(d).saturating_add(other.get(d));
        }
        out
    }

    /// True if any dimension of `self` is larger than in `other`.
    pub fn exceeds(&self, other: &CostVector) -> bool {
        (0..4).any(|d| self.get(d) > other.get(d))
    }
}

/// Per-dimension limits. `None` means unlimited.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub usd_micros: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub steps: Option<u64>,
}

impl Limits {
    pub fn get(&self, dim: usize) -> Option<u64> {
        match dim {
            0 => self.usd_micros,
            1 => self.input_tokens,
            2 => self.output_tokens,
            3 => self.steps,
            _ => unreachable!(),
        }
    }

    fn as_cost(&self) -> CostVector {
        CostVector {
            usd_micros: self.usd_micros.unwrap_or(0),
            input_tokens: self.input_tokens.unwrap_or(0),
            output_tokens: self.output_tokens.unwrap_or(0),
            steps: self.steps.unwrap_or(0),
        }
    }
}

pub type AccountId = u32;
pub type ReservationId = u64;

/// Why a reservation or sub-account didn't fit.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{dimension}: needs {needed}, only {available} left in account {account}")]
pub struct Exceeded {
    pub account: AccountId,
    pub dimension: &'static str,
    pub needed: u64,
    pub available: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LedgerError {
    #[error("budget exceeded: {0}")]
    Exceeded(Exceeded),
    #[error("account {0} does not exist or is closed")]
    UnknownAccount(AccountId),
    #[error("reservation {0} does not exist")]
    UnknownReservation(ReservationId),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub limits: Limits,
    pub reserved: CostVector,
    pub spent: CostVector,
    pub parent: Option<AccountId>,
    pub closed: bool,
}

#[derive(Debug, Clone)]
struct Reservation {
    /// For each dimension, the accounts charged (the path up to and including
    /// the first account that limits that dimension, or the root).
    paths: [Vec<AccountId>; 4],
    amount: CostVector,
}

/// What `settle` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settlement {
    /// The actual cost was higher than the reservation in some dimension.
    pub overshoot: bool,
}

#[derive(Debug, Default)]
pub struct Ledger {
    accounts: Vec<Account>,
    reservations: std::collections::HashMap<ReservationId, Reservation>,
    next_reservation: ReservationId,
}

impl Ledger {
    /// A ledger with a root account.
    pub fn new(root: Limits) -> Self {
        let mut l = Self::default();
        l.accounts.push(Account {
            limits: root,
            reserved: CostVector::default(),
            spent: CostVector::default(),
            parent: None,
            closed: false,
        });
        l
    }

    pub const ROOT: AccountId = 0;

    pub fn account(&self, id: AccountId) -> Option<&Account> {
        self.accounts.get(id as usize)
    }

    fn open(&self, id: AccountId) -> Result<&Account, LedgerError> {
        match self.accounts.get(id as usize) {
            Some(a) if !a.closed => Ok(a),
            _ => Err(LedgerError::UnknownAccount(id)),
        }
    }

    /// The accounts a charge in `dim` from `id` touches: up the tree until an
    /// account that limits `dim` (inclusive), or the root.
    fn path(&self, id: AccountId, dim: usize) -> Vec<AccountId> {
        let mut out = vec![id];
        let mut cur = id;
        while self.accounts[cur as usize].limits.get(dim).is_none() {
            match self.accounts[cur as usize].parent {
                Some(p) => {
                    out.push(p);
                    cur = p;
                }
                None => break,
            }
        }
        out
    }

    fn available(&self, id: AccountId, dim: usize) -> Option<u64> {
        let a = &self.accounts[id as usize];
        a.limits
            .get(dim)
            .map(|lim| lim.saturating_sub(a.spent.get(dim).saturating_add(a.reserved.get(dim))))
    }

    fn check(
        &self,
        paths: &[Vec<AccountId>; 4],
        amount: &CostVector,
        force: bool,
    ) -> Result<(), LedgerError> {
        if force {
            return Ok(());
        }
        for (dim, path) in paths.iter().enumerate() {
            let need = amount.get(dim);
            if need == 0 {
                continue;
            }
            for &acc in path {
                if let Some(avail) = self.available(acc, dim) {
                    if need > avail {
                        return Err(LedgerError::Exceeded(Exceeded {
                            account: acc,
                            dimension: DIMENSIONS[dim],
                            needed: need,
                            available: avail,
                        }));
                    }
                }
            }
        }
        Ok(())
    }

    /// Reserve `amount` for an effect charged to account `id`. All or nothing.
    /// With `force`, skip the limit check (used when replaying a recording).
    pub fn reserve(
        &mut self,
        id: AccountId,
        amount: CostVector,
        force: bool,
    ) -> Result<ReservationId, LedgerError> {
        self.open(id)?;
        let paths: [Vec<AccountId>; 4] = std::array::from_fn(|d| self.path(id, d));
        self.check(&paths, &amount, force)?;
        for (dim, path) in paths.iter().enumerate() {
            for &acc in path {
                let r = self.accounts[acc as usize].reserved.get_mut(dim);
                *r = r.saturating_add(amount.get(dim));
            }
        }
        let rid = self.next_reservation;
        self.next_reservation += 1;
        self.reservations.insert(rid, Reservation { paths, amount });
        Ok(rid)
    }

    /// Replace a reservation with the actual cost. Actual cost is charged in
    /// full even if it exceeds the reservation; that case is reported.
    pub fn settle(
        &mut self,
        rid: ReservationId,
        actual: CostVector,
    ) -> Result<Settlement, LedgerError> {
        let res = self
            .reservations
            .remove(&rid)
            .ok_or(LedgerError::UnknownReservation(rid))?;
        for (dim, path) in res.paths.iter().enumerate() {
            for &acc in path {
                let a = &mut self.accounts[acc as usize];
                *a.reserved.get_mut(dim) -= res.amount.get(dim);
                let spent = a.spent.get_mut(dim);
                *spent = spent.saturating_add(actual.get(dim));
            }
        }
        Ok(Settlement {
            overshoot: actual.exceeds(&res.amount),
        })
    }

    /// Open a sub-account. Every dimension it limits is carved from its
    /// ancestors up front. With `force`, skip the check (replay).
    pub fn open_child(
        &mut self,
        parent: AccountId,
        limits: Limits,
        force: bool,
    ) -> Result<AccountId, LedgerError> {
        self.open(parent)?;
        let carve = limits.as_cost();
        let paths: [Vec<AccountId>; 4] = std::array::from_fn(|d| self.path(parent, d));
        self.check(&paths, &carve, force)?;
        for (dim, path) in paths.iter().enumerate() {
            for &acc in path {
                let r = self.accounts[acc as usize].reserved.get_mut(dim);
                *r = r.saturating_add(carve.get(dim));
            }
        }
        self.accounts.push(Account {
            limits,
            reserved: CostVector::default(),
            spent: CostVector::default(),
            parent: Some(parent),
            closed: false,
        });
        Ok((self.accounts.len() - 1) as AccountId)
    }

    /// Roll back a freshly opened child whose journal append failed: release
    /// the carved reservations without charging anything and remove it.
    pub fn discard_child(&mut self, id: AccountId) -> Result<(), LedgerError> {
        let acc = self.open(id)?.clone();
        let parent = acc.parent.ok_or(LedgerError::UnknownAccount(id))?;
        if acc.spent != CostVector::default() || acc.reserved != CostVector::default() {
            return Err(LedgerError::UnknownAccount(id));
        }
        if self
            .reservations
            .values()
            .any(|r| r.paths.iter().any(|p| p.contains(&id)))
        {
            return Err(LedgerError::UnknownAccount(id));
        }
        if id as usize + 1 != self.accounts.len() {
            return Err(LedgerError::UnknownAccount(id));
        }
        for dim in 0..4 {
            if let Some(limit) = acc.limits.get(dim) {
                for anc in self.path(parent, dim) {
                    let a = &mut self.accounts[anc as usize];
                    *a.reserved.get_mut(dim) -= limit;
                }
            }
        }
        self.accounts.pop();
        Ok(())
    }

    /// Close a sub-account: its carved reservations become its actual spend,
    /// and the unused remainder returns to its ancestors. Outstanding
    /// reservations inside it are charged as spent (worst case).
    pub fn close_child(&mut self, id: AccountId) -> Result<CostVector, LedgerError> {
        let acc = self.open(id)?.clone();
        let parent = acc.parent.ok_or(LedgerError::UnknownAccount(id))?;
        // Close open descendants first, so their carved budgets settle into this account.
        let children: Vec<AccountId> = (0..self.accounts.len() as AccountId)
            .filter(|&c| {
                self.accounts[c as usize].parent == Some(id) && !self.accounts[c as usize].closed
            })
            .collect();
        for c in children {
            self.close_child(c)?;
        }
        // Charge any reservations still open in this account or below it.
        let inside: Vec<ReservationId> = self
            .reservations
            .iter()
            .filter(|(_, r)| r.paths.iter().any(|p| p.contains(&id)))
            .map(|(rid, _)| *rid)
            .collect();
        for rid in inside {
            let amount = self.reservations[&rid].amount;
            self.settle(rid, amount)?;
        }
        let acc = self.accounts[id as usize].clone();
        for dim in 0..4 {
            if let Some(limit) = acc.limits.get(dim) {
                for anc in self.path(parent, dim) {
                    let a = &mut self.accounts[anc as usize];
                    *a.reserved.get_mut(dim) -= limit;
                    let spent = a.spent.get_mut(dim);
                    *spent = spent.saturating_add(acc.spent.get(dim));
                }
            }
        }
        self.accounts[id as usize].closed = true;
        Ok(acc.spent)
    }

    /// Remaining amount per dimension for an account, taking ancestors into
    /// account. `None` means unlimited.
    pub fn remaining(&self, id: AccountId) -> [Option<u64>; 4] {
        std::array::from_fn(|dim| {
            self.path(id, dim)
                .into_iter()
                .filter_map(|a| self.available(a, dim))
                .min()
        })
    }

    /// Check the ledger invariant. Returns a description of the first violation.
    pub fn check_invariant(&self) -> Result<(), String> {
        for (i, a) in self.accounts.iter().enumerate() {
            for (dim, name) in DIMENSIONS.iter().enumerate() {
                if let Some(limit) = a.limits.get(dim) {
                    let used = a.spent.get(dim) + a.reserved.get(dim);
                    if used > limit && !a.closed {
                        return Err(format!(
                            "account {i} {}: spent+reserved {used} > limit {limit}",
                            name
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn usd(n: u64) -> CostVector {
        CostVector {
            usd_micros: n,
            ..Default::default()
        }
    }

    fn limit_usd(n: u64) -> Limits {
        Limits {
            usd_micros: Some(n),
            ..Default::default()
        }
    }

    #[test]
    fn refuses_when_the_worst_case_does_not_fit() {
        let mut l = Ledger::new(limit_usd(100));
        let r = l.reserve(Ledger::ROOT, usd(60), false).unwrap();
        let err = l.reserve(Ledger::ROOT, usd(50), false).unwrap_err();
        assert!(matches!(
            err,
            LedgerError::Exceeded(Exceeded {
                needed: 50,
                available: 40,
                ..
            })
        ));
        // Settling below the reservation frees the difference.
        l.settle(r, usd(10)).unwrap();
        l.reserve(Ledger::ROOT, usd(50), false).unwrap();
    }

    #[test]
    fn children_are_carved_from_the_parent_and_return_the_rest() {
        let mut l = Ledger::new(limit_usd(100));
        let child = l.open_child(Ledger::ROOT, limit_usd(30), false).unwrap();
        assert_eq!(l.remaining(Ledger::ROOT)[0], Some(70));
        // The child can't spend more than its slice, even though the parent has more.
        assert!(l.reserve(child, usd(31), false).is_err());
        let r = l.reserve(child, usd(20), false).unwrap();
        l.settle(r, usd(5)).unwrap();
        assert_eq!(l.close_child(child).unwrap().usd_micros, 5);
        assert_eq!(l.remaining(Ledger::ROOT)[0], Some(95));
    }

    #[test]
    fn a_child_cannot_be_carved_bigger_than_what_is_left() {
        let mut l = Ledger::new(limit_usd(100));
        l.reserve(Ledger::ROOT, usd(80), false).unwrap();
        assert!(l.open_child(Ledger::ROOT, limit_usd(30), false).is_err());
    }

    #[test]
    fn unlimited_dimensions_in_a_child_draw_on_the_parent() {
        let mut l = Ledger::new(Limits {
            steps: Some(3),
            ..Default::default()
        });
        let child = l.open_child(Ledger::ROOT, limit_usd(10), false).unwrap();
        let one_step = CostVector {
            steps: 1,
            ..Default::default()
        };
        for _ in 0..3 {
            let r = l.reserve(child, one_step, false).unwrap();
            l.settle(r, one_step).unwrap();
        }
        assert!(l.reserve(Ledger::ROOT, one_step, false).is_err());
    }

    #[test]
    fn closing_a_child_closes_its_children_and_keeps_their_spend() {
        let mut l = Ledger::new(limit_usd(100));
        let child = l.open_child(Ledger::ROOT, limit_usd(50), false).unwrap();
        let grandchild = l.open_child(child, limit_usd(20), false).unwrap();
        let r = l.reserve(grandchild, usd(15), false).unwrap();
        l.settle(r, usd(7)).unwrap();
        l.close_child(child).unwrap();
        assert!(l.account(grandchild).unwrap().closed);
        assert_eq!(l.account(Ledger::ROOT).unwrap().spent.usd_micros, 7);
        assert_eq!(l.remaining(Ledger::ROOT)[0], Some(93));
    }

    #[test]
    fn overshoot_is_charged_and_reported() {
        let mut l = Ledger::new(limit_usd(100));
        let r = l.reserve(Ledger::ROOT, usd(10), false).unwrap();
        assert!(l.settle(r, usd(15)).unwrap().overshoot);
        assert_eq!(l.account(Ledger::ROOT).unwrap().spent.usd_micros, 15);
    }

    // ------------------------------------------------------------ property test

    #[derive(Debug, Clone)]
    enum Op {
        Reserve { account: usize, amount: CostVector },
        Settle { which: usize, fraction_pct: u64 },
        OpenChild { parent: usize, limits: Limits },
        CloseChild { which: usize },
    }

    fn cost() -> impl Strategy<Value = CostVector> {
        (0..50u64, 0..50u64, 0..50u64, 0..3u64).prop_map(|(a, b, c, d)| CostVector {
            usd_micros: a,
            input_tokens: b,
            output_tokens: c,
            steps: d,
        })
    }

    fn limits() -> impl Strategy<Value = Limits> {
        let dim = || prop_oneof![Just(None), (0..200u64).prop_map(Some)];
        (dim(), dim(), dim(), dim()).prop_map(|(a, b, c, d)| Limits {
            usd_micros: a,
            input_tokens: b,
            output_tokens: c,
            steps: d,
        })
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            4 => (0..8usize, cost()).prop_map(|(account, amount)| Op::Reserve { account, amount }),
            3 => (0..16usize, 0..=100u64).prop_map(|(which, fraction_pct)| Op::Settle { which, fraction_pct }),
            1 => (0..8usize, limits()).prop_map(|(parent, limits)| Op::OpenChild { parent, limits }),
            1 => (0..8usize).prop_map(|which| Op::CloseChild { which }),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]

        /// Whatever sequence of operations happens, as long as actual costs
        /// don't exceed reservations, no account ever goes over its limit.
        #[test]
        fn the_invariant_holds_under_any_sequence(root in limits(), ops in prop::collection::vec(op(), 1..120)) {
            let mut l = Ledger::new(root);
            let mut open_res: Vec<(ReservationId, CostVector)> = Vec::new();
            for op in ops {
                let accounts = l.accounts.len();
                match op {
                    Op::Reserve { account, amount } => {
                        if let Ok(r) = l.reserve((account % accounts) as AccountId, amount, false) {
                            open_res.push((r, amount));
                        }
                    }
                    Op::Settle { which, fraction_pct } => {
                        if !open_res.is_empty() {
                            let (r, amount) = open_res.remove(which % open_res.len());
                            let actual = CostVector {
                                usd_micros: amount.usd_micros * fraction_pct / 100,
                                input_tokens: amount.input_tokens * fraction_pct / 100,
                                output_tokens: amount.output_tokens * fraction_pct / 100,
                                steps: amount.steps * fraction_pct / 100,
                            };
                            // Reservations inside a closed child were already settled.
                            let _ = l.settle(r, actual);
                        }
                    }
                    Op::OpenChild { parent, limits } => {
                        let _ = l.open_child((parent % accounts) as AccountId, limits, false);
                    }
                    Op::CloseChild { which } => {
                        let id = (which % accounts) as AccountId;
                        if id != Ledger::ROOT {
                            let _ = l.close_child(id);
                        }
                    }
                }
                prop_assert_eq!(l.check_invariant(), Ok(()));
            }
        }
    }
}
