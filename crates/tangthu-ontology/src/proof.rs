//! Bounded stack-inline total-order `ProofLattice` (`Copy`, zero heap allocations) implementing
//! `ascent::Lattice` for guaranteed monotonic fixpoint convergence on arbitrary cyclic graphs.

use std::cmp::Ordering;
use tangthu_types::{SymbolId, Validity};

/// Maximum number of root support claim IDs retained per lattice witness to keep convergence
/// strictly bounded even on cyclic graphs.
pub const MAX_PROOF_SUPPORT: usize = 8;

/// Stack-inline bounded lattice value carried by every inferred fact in Stage-2 `ascent` reasoning.
///
/// - `confidence_bps`: Fixed-point confidence in `[0, 10_000]` (`10_000 == 1.0000`).
/// - `validity`: Intersected valid-time interval across all premises.
/// - `support_claims()`: Minimal sorted slice of root `Claim` symbol IDs (zero heap allocation).
///
/// Ordered by [`Self::rank_cmp`] into a strict total order so `ascent` `lattice` relations store
/// at most one canonical best derivation per `(subject, predicate, object)` triple.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProofLattice {
    pub confidence_bps: u16,
    pub validity: Validity,
    support_buf: [SymbolId; MAX_PROOF_SUPPORT],
    support_len: u8,
}

impl ProofLattice {
    pub const fn axiom(claim_id: SymbolId, confidence_bps: u16, validity: Validity) -> Self {
        let mut support_buf = [SymbolId(0); MAX_PROOF_SUPPORT];
        support_buf[0] = claim_id;
        let clamped = if confidence_bps > 10_000 {
            10_000
        } else {
            confidence_bps
        };
        Self {
            confidence_bps: clamped,
            validity,
            support_buf,
            support_len: 1,
        }
    }

    /// Sorted slice of root support claim `SymbolId`s explaining why this fact holds.
    pub fn support_claims(&self) -> &[SymbolId] {
        &self.support_buf[..self.support_len as usize]
    }

    /// Conjunction (`AND`) across two premises of a rule body with zero heap allocations:
    /// confidence takes the conservative minimum, validity intersects, supports merge up to cap.
    pub fn compose(&self, rhs: &Self) -> Option<Self> {
        let validity = self.validity.intersects(&rhs.validity)?;
        let confidence_bps = self.confidence_bps.min(rhs.confidence_bps);

        let a = self.support_claims();
        let b = rhs.support_claims();
        let mut merged = [SymbolId(0); MAX_PROOF_SUPPORT];
        let mut len = 0usize;
        let (mut i, mut j) = (0usize, 0usize);

        // Linear sorted merge with deduplication capped at MAX_PROOF_SUPPORT
        while len < MAX_PROOF_SUPPORT && (i < a.len() || j < b.len()) {
            let next = match (a.get(i), b.get(j)) {
                (Some(&va), Some(&vb)) => match va.cmp(&vb) {
                    Ordering::Less => {
                        i += 1;
                        va
                    }
                    Ordering::Greater => {
                        j += 1;
                        vb
                    }
                    Ordering::Equal => {
                        i += 1;
                        j += 1;
                        va
                    }
                },
                (Some(&va), None) => {
                    i += 1;
                    va
                }
                (None, Some(&vb)) => {
                    j += 1;
                    vb
                }
                (None, None) => break,
            };
            if len == 0 || merged[len - 1] != next {
                merged[len] = next;
                len += 1;
            }
        }

        Some(Self {
            confidence_bps,
            validity,
            support_buf: merged,
            support_len: len as u8,
        })
    }

    /// Strict total preference order over proof witnesses:
    /// 1. Higher `confidence_bps` is strictly better.
    /// 2. Fewer `support_claims` is strictly better (Occam's razor — simpler proof).
    /// 3. Earlier `valid_from` (`None` = `-inf`) and later `valid_until` (`None` = `+inf`).
    /// 4. Lexicographically smaller `support_claims` for complete tie-breaking determinism.
    pub fn rank_cmp(&self, other: &Self) -> Ordering {
        self.confidence_bps
            .cmp(&other.confidence_bps)
            .then_with(|| other.support_len.cmp(&self.support_len))
            .then_with(|| {
                other
                    .validity
                    .valid_from
                    .unwrap_or(i64::MIN)
                    .cmp(&self.validity.valid_from.unwrap_or(i64::MIN))
            })
            .then_with(|| {
                self.validity
                    .valid_until
                    .unwrap_or(i64::MAX)
                    .cmp(&other.validity.valid_until.unwrap_or(i64::MAX))
            })
            .then_with(|| other.support_claims().cmp(self.support_claims()))
    }

    /// Lattice join (`OR` across alternative derivation paths): commutative, associative, idempotent.
    pub fn join(&self, other: &Self) -> Self {
        match self.rank_cmp(other) {
            Ordering::Less => *other,
            Ordering::Equal | Ordering::Greater => *self,
        }
    }
}

impl Ord for ProofLattice {
    fn cmp(&self, other: &Self) -> Ordering {
        self.rank_cmp(other)
    }
}

impl PartialOrd for ProofLattice {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl ascent::Lattice for ProofLattice {
    fn meet_mut(&mut self, other: Self) -> bool {
        if other.rank_cmp(self) == Ordering::Less {
            *self = other;
            true
        } else {
            false
        }
    }

    fn join_mut(&mut self, other: Self) -> bool {
        if other.rank_cmp(self) == Ordering::Greater {
            *self = other;
            true
        } else {
            false
        }
    }
}
