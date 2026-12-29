//! How Hail packs a call into an int32: whether it is phased in the lowest bit, how many alleles it has in
//! the next two, and the alleles as one number in the rest.
//!
//! Not built: more than two alleles, which Hail 2 does not have either.

/// The packed call of these alleles. `None` if there are more than two, or they are too large.
pub fn pack(alleles: &[u32], phased: bool) -> Option<i32> {
    let of_pair = |j: u32, k: u32| {
        let (j, k) = (u64::from(j), u64::from(k));
        k * (k + 1) / 2 + j
    };
    let alleles_as_one = match *alleles {
        [] => 0,
        [j] => u64::from(j),
        [j, k] if phased => of_pair(j, j.checked_add(k)?),
        [j, k] => of_pair(j.min(k), j.max(k)),
        _ => return None,
    };
    let alleles_as_one = u32::try_from(alleles_as_one).ok();
    let alleles_as_one = alleles_as_one.filter(|number| number >> 29 == 0)?;
    let ploidy = u32::try_from(alleles.len()).expect("at most 2");
    Some((alleles_as_one << 3 | ploidy << 1 | u32::from(phased)).cast_signed())
}

/// The alleles of a packed call, and whether it is phased. `None` if [`pack`] does not make this number.
pub fn unpack(call: i32) -> Option<(Vec<u32>, bool)> {
    let phased = call & 1 == 1;
    let alleles_as_one = call.cast_unsigned() >> 3;
    let alleles = match (call >> 1) & 3 {
        0 if alleles_as_one == 0 => vec![],
        1 => vec![alleles_as_one],
        2 => {
            let (j, k) = pair(alleles_as_one);
            vec![j, if phased { k - j } else { k }]
        }
        _ => return None,
    };
    Some((alleles, phased))
}

/// The alleles of a packed call, one by one.
pub(crate) fn alleles(call: i32) -> impl Iterator<Item = u32> {
    let representation = call.cast_unsigned() >> 3;
    let ploidy = (call >> 1).cast_unsigned() & 3;
    let each = match ploidy {
        0 => [0, 0],
        1 => [representation, 0],
        _ => {
            let (j, k) = pair(representation);
            [j, if call & 1 == 1 { k - j } else { k }]
        }
    };
    each.into_iter().take(ploidy.min(2) as usize)
}

/// The pair with this number. Pairs `(j, k)` with `j <= k` are numbered along `k`: (0,0), (0,1), (1,1),
/// (0,2), … A phased call `j|k` is stored as the pair `(j, j + k)`.
pub(crate) fn pair(index: u32) -> (u32, u32) {
    // The largest k with k (k + 1) / 2 <= index. An index has at most 29 bits, so f64 is exact
    // enough to need no correction beyond the floor.
    let k = ((f64::from(index) * 8.0 + 1.0).sqrt() - 1.0) / 2.0;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "k is between 0 and 2^15"
    )]
    let k = k as u32;
    (index - k * (k + 1) / 2, k)
}
