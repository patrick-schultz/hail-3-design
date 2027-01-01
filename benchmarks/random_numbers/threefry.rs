//! Hail 2's random function: PMAC over Threefry with 20 rounds (`Random.scala`).

const KEY: [u64; 5] = {
    let k: [u64; 4] = [
        0x215d6dfdb7dfdf6b,
        0x045cfa043329c49f,
        0x9ec75a93692444dd,
        0x1284681663220f1c,
    ];
    [
        k[0],
        k[1],
        k[2],
        k[3],
        k[0] ^ k[1] ^ k[2] ^ k[3] ^ 0x1bd11bdaa9fc1a22,
    ]
};
const STATIC: u64 = -1i64 as u64;
const WHOLE: u64 = -2i64 as u64;
const PADDED: u64 = -3i64 as u64;

/// Threefry on `N` blocks at once, each of four words. The rounds are written out, since the compiler does not unroll
/// a loop over them.
#[inline(always)]
fn encrypt<const N: usize>(tweak: u64, counter: [u64; N], x: &mut [[u64; N]; 4]) {
    four_rounds::<N, 0, 14, 16, 52, 57, 23, 40, 5, 37>(tweak, &counter, x);
    four_rounds::<N, 1, 25, 33, 46, 12, 58, 22, 32, 32>(tweak, &counter, x);
    four_rounds::<N, 2, 14, 16, 52, 57, 23, 40, 5, 37>(tweak, &counter, x);
    four_rounds::<N, 3, 25, 33, 46, 12, 58, 22, 32, 32>(tweak, &counter, x);
    four_rounds::<N, 4, 14, 16, 52, 57, 23, 40, 5, 37>(tweak, &counter, x);
    add_key::<N, 5>(tweak, &counter, x);
}

#[rustfmt::skip]
#[inline(always)]
fn four_rounds<
    const N: usize, const S: usize,
    const A: u32, const B: u32, const C: u32, const D: u32, const E: u32, const F: u32, const G: u32, const H: u32,
>(tweak: u64, counter: &[u64; N], x: &mut [[u64; N]; 4]) {
    add_key::<N, S>(tweak, counter, x);
    mix::<N, 0, 1, A>(x);
    mix::<N, 2, 3, B>(x);
    mix::<N, 0, 3, C>(x);
    mix::<N, 2, 1, D>(x);
    mix::<N, 0, 1, E>(x);
    mix::<N, 2, 3, F>(x);
    mix::<N, 0, 3, G>(x);
    mix::<N, 2, 1, H>(x);
}

#[inline(always)]
fn mix<const N: usize, const TO: usize, const FROM: usize, const R: u32>(x: &mut [[u64; N]; 4]) {
    for i in 0..N {
        x[TO][i] = x[TO][i].wrapping_add(x[FROM][i]);
        x[FROM][i] = x[FROM][i].rotate_left(R) ^ x[TO][i];
    }
}

#[inline(always)]
fn add_key<const N: usize, const S: usize>(tweak: u64, counter: &[u64; N], x: &mut [[u64; N]; 4]) {
    for i in 0..N {
        let t = [tweak, counter[i], tweak ^ counter[i]];
        x[0][i] = x[0][i].wrapping_add(KEY[S % 5]);
        x[1][i] = x[1][i]
            .wrapping_add(KEY[(S + 1) % 5])
            .wrapping_add(t[S % 3]);
        x[2][i] = x[2][i]
            .wrapping_add(KEY[(S + 2) % 5])
            .wrapping_add(t[(S + 1) % 3]);
        x[3][i] = x[3][i]
            .wrapping_add(KEY[(S + 3) % 5])
            .wrapping_add(S as u64);
    }
}

/// The block of a call in the script, which is the same for every row.
pub fn call(session: i64, call: i64) -> [u64; 4] {
    let mut x = [[session as u64], [call as u64], [0], [0]];
    encrypt(STATIC, [0], &mut x);
    x.map(|[w]| w)
}

/// 256 bits for a uid.
pub fn bits(call: [u64; 4], uid: &[i64]) -> [u64; 4] {
    let mut sum = call;
    let (last, whole) = match uid.len() {
        0 => (&uid[..0], &uid[..0]),
        n => (&uid[(n - 1) / 4 * 4..], &uid[..(n - 1) / 4 * 4]),
    };
    for (i, block) in whole.chunks(4).enumerate() {
        let mut x = [0, 1, 2, 3].map(|j| [block[j] as u64]);
        encrypt(i as u64, [0], &mut x);
        (0..4).for_each(|j| sum[j] ^= x[j][0]);
    }
    (0..last.len()).for_each(|j| sum[j] ^= last[j] as u64);
    if last.len() < 4 {
        sum[last.len()] ^= 1;
    }
    let mut x = sum.map(|w| [w]);
    encrypt(if last.len() < 4 { PADDED } else { WHOLE }, [0], &mut x);
    x.map(|[w]| w)
}

/// Hail 2's uniform number in [0, 1), which uses every bit that a float can hold.
#[inline(always)]
pub fn uniform(x: [u64; 4]) -> f64 {
    let (mut exponent, mut first) = (1022u64, x[3]);
    for next in [x[2], x[1], x[0]] {
        if first != 0 {
            break;
        }
        (exponent, first) = (exponent - 64, next);
    }
    f64::from_bits(((exponent - first.trailing_zeros() as u64) << 52) | (x[0] >> 12))
}

/// One block for each entry, `N` at once. A row has two numbers, as in Hail 2, and a column one.
#[inline(always)]
pub fn each_entry<const N: usize>(
    call: [u64; 4],
    row: [i64; 2],
    out: &mut [f64],
    f: impl Fn([u64; 4]) -> f64,
) {
    let base = [
        call[0] ^ row[0] as u64,
        call[1] ^ row[1] as u64,
        call[2],
        call[3] ^ 1,
    ];
    let (chunks, rest) = out.as_chunks_mut::<N>();
    let done = chunks.len() * N;
    for (k, chunk) in chunks.iter_mut().enumerate() {
        let mut x = base.map(|w| [w; N]);
        (0..N).for_each(|i| x[2][i] ^= (k * N + i) as u64);
        encrypt(PADDED, [0; N], &mut x);
        (0..N).for_each(|i| chunk[i] = f([x[0][i], x[1][i], x[2][i], x[3][i]]));
    }
    for (i, v) in rest.iter_mut().enumerate() {
        *v = f(bits(call, &[row[0], row[1], (done + i) as i64]));
    }
}
