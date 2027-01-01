//! The random function of Hail 3: PMAC over AES-128.
//!
//! Each call in a script has a key of its own, which is made from the global seed and the seed of the call. A uid is cut
//! into blocks of two integers. All but the last are encrypted and added up (XOR), then the last one is added, and the
//! sum is encrypted. Before each encryption a mask is added, which says where the block is in the uid, or that it is
//! the last one, whether it was full, and which block of random bits is wanted. So for a uid of one or two integers a
//! number takes one encryption.

use aes::cipher::{BlockCipherEncrypt, KeyInit};
use aes::{Aes128Enc, Block};

/// Chosen at random, once.
const KEY: u128 = 0x215d6dfdb7dfdf6b_045cfa043329c49f;

/// What a mask is for.
const INNER: u64 = 0;
const WHOLE: u64 = 1;
const PADDED: u64 = 2;

/// The two words of a block as one number.
#[inline(always)]
fn block(a: u64, b: u64) -> u128 {
    a as u128 | (b as u128) << 64
}

#[inline(always)]
fn words(block: u128) -> [u64; 2] {
    [block as u64, (block >> 64) as u64]
}

#[inline(always)]
fn encrypt<const N: usize>(cipher: &Aes128Enc, blocks: [u128; N]) -> [u128; N] {
    let mut blocks = blocks.map(|block| Block::from(block.to_le_bytes()));
    cipher.encrypt_blocks(&mut blocks);
    blocks.map(|block| u128::from_le_bytes(block.into()))
}

fn one(cipher: &Aes128Enc, block: u128) -> u128 {
    let [block] = encrypt(cipher, [block]);
    block
}

/// A call of a random function in a script.
pub struct Call {
    cipher: Aes128Enc,
    whole: u128,
    padded: u128,
}

impl Call {
    pub fn new(global_seed: i64, seed: i64) -> Call {
        let cipher = Aes128Enc::new(&KEY.to_le_bytes().into());
        let key = one(&cipher, block(global_seed as u64, seed as u64));
        let cipher = Aes128Enc::new(&key.to_le_bytes().into());
        let [whole, padded] = [WHOLE, PADDED].map(|kind| one(&cipher, block(0, kind)));
        Call {
            cipher,
            whole,
            padded,
        }
    }

    /// 128 random bits for a uid. `counter` gives more.
    pub fn bits(&self, uid: &[i64], counter: u64) -> [u64; 2] {
        let (inner, last) = uid.split_at(uid.len().saturating_sub(1) / 2 * 2);
        let mut sum = 0;
        for (i, [a, b]) in inner.as_chunks().0.iter().enumerate() {
            let mask = one(&self.cipher, block(i as u64, INNER));
            sum ^= one(&self.cipher, block(*a as u64, *b as u64) ^ mask);
        }
        let (kind, last) = match *last {
            [a, b] => (WHOLE, block(a as u64, b as u64)),
            [a] => (PADDED, block(a as u64, 1)),
            _ => (PADDED, block(1, 0)),
        };
        let mask = one(&self.cipher, block(counter, kind));
        words(one(&self.cipher, sum ^ last ^ mask))
    }

    /// A number for each entry of a row, `N` at once.
    pub fn each_entry<const N: usize>(&self, row: i64, out: &mut [f64]) {
        for (k, chunk) in out.chunks_mut(N).enumerate() {
            let uid = |i| block(row as u64, (k * N + i) as u64);
            let bits = encrypt::<N>(&self.cipher, std::array::from_fn(|i| uid(i) ^ self.whole));
            chunk
                .iter_mut()
                .zip(bits)
                .for_each(|(v, x)| *v = uniform(words(x)));
        }
    }

    /// A number for each of a list of uids of one integer, as for the rows of a table.
    pub fn each_row<const N: usize>(&self, uids: &[i64], out: &mut [f64]) {
        for (chunk, uids) in out.chunks_mut(N).zip(uids.chunks(N)) {
            let uid = |i: usize| block(uids.get(i).map_or(0, |uid| *uid as u64), 1);
            let bits = encrypt::<N>(&self.cipher, std::array::from_fn(|i| uid(i) ^ self.padded));
            chunk
                .iter_mut()
                .zip(bits)
                .for_each(|(v, x)| *v = uniform(words(x)));
        }
    }
}

/// A uniform number in [0, 1) that uses every bit a float can hold, made the way Hail 2 does: the number of zeros that
/// one word ends in gives the exponent, and the other word the digits.
#[inline(always)]
pub fn uniform([digits, zeros]: [u64; 2]) -> f64 {
    if zeros == 0 {
        // Once in 2⁶⁴.
        return f64::from_bits((958 << 52) | (digits >> 12));
    }
    f64::from_bits(((1022 - zeros.trailing_zeros() as u64) << 52) | (digits >> 12))
}
