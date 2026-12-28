//! The byte layout `ProofReader.sol` reads: big-endian counts, a base element in four bytes, an extension element as
//! its four coefficients, and a digest as one 32-byte word holding element i in bits 32i to 32i + 31.

use anyhow::{Result, ensure};
use slop_algebra::{AbstractExtensionField, PrimeField32};
use slop_multilinear::MleEval;
use slop_sumcheck::PartialSumcheckProof;

use crate::vectors::{EF, F};

#[derive(Default)]
pub struct Writer {
    pub bytes: Vec<u8>,
}

impl Writer {
    /// A count in `width` bytes, which must hold it.
    /// Error cases:
    /// - `n` does not fit `width` bytes
    pub fn count(&mut self, n: usize, width: usize) -> Result<()> {
        ensure!(width == 8 || n < 1usize << (8 * width), "{n} does not fit {width} bytes");
        self.bytes.extend_from_slice(&n.to_be_bytes()[8 - width..]);
        Ok(())
    }

    /// `n` in one byte.
    /// Error cases:
    /// - `n` does not fit one byte
    pub fn u8(&mut self, n: usize) -> Result<()> {
        self.count(n, 1)
    }

    /// `n` in two bytes.
    /// Error cases:
    /// - `n` does not fit two bytes
    pub fn u16(&mut self, n: usize) -> Result<()> {
        self.count(n, 2)
    }

    /// `n` in four bytes.
    /// Error cases:
    /// - `n` does not fit four bytes
    pub fn u32(&mut self, n: usize) -> Result<()> {
        self.count(n, 4)
    }

    pub fn base(&mut self, x: F) {
        self.bytes.extend_from_slice(&x.as_canonical_u32().to_be_bytes());
    }

    pub fn bases(&mut self, xs: &[F]) {
        xs.iter().for_each(|x| self.base(*x));
    }

    pub fn ext(&mut self, e: EF) {
        let c: &[F] = e.as_base_slice();
        c.iter().for_each(|x| self.base(*x));
    }

    pub fn exts(&mut self, es: &[EF]) {
        es.iter().for_each(|e| self.ext(*e));
    }

    pub fn digest(&mut self, d: [F; 8]) {
        d.iter().rev().for_each(|x| self.base(*x));
    }

    pub fn digests(&mut self, ds: &[[F; 8]]) {
        ds.iter().for_each(|d| self.digest(*d));
    }

    /// A count of extension elements in `width` bytes, then them.
    /// Error cases:
    /// - the count does not fit `width` bytes
    pub fn counted_exts(&mut self, es: &[EF], width: usize) -> Result<()> {
        self.count(es.len(), width)?;
        self.exts(es);
        Ok(())
    }

    /// An evaluation's values, counted in `width` bytes.
    /// Error cases:
    /// - the count does not fit `width` bytes
    pub fn mle_eval(&mut self, e: &MleEval<EF>, width: usize) -> Result<()> {
        self.counted_exts(e, width)
    }

    /// A `PartialSumcheckProof` as `Sumcheck.read` reads it.
    /// Error cases:
    /// - a count does not fit its width
    pub fn sumcheck(&mut self, p: &PartialSumcheckProof<EF>) -> Result<()> {
        self.u16(p.univariate_polys.len())?;
        for poly in &p.univariate_polys {
            self.counted_exts(&poly.coefficients, 1)?;
        }
        self.ext(p.claimed_sum);
        self.counted_exts(p.point_and_eval.0.to_vec().as_slice(), 2)?;
        self.ext(p.point_and_eval.1);
        Ok(())
    }
}
