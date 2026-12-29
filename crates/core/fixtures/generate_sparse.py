"""Write sparse_methods.json: what Hail 2 returns for hl.vds.sample_qc and hl.vds.interval_coverage on generated data.

    JAVA_HOME=<a JDK> uv run --no-project --python 3.11 --with hail==0.2.139 --with setuptools \
        python crates/core/fixtures/generate_sparse.py

A call is written as the int32 Hail packs it into. An output that Hail 2 has as a tuple is a field for each threshold.
"""

import json
import random
import tempfile
from pathlib import Path

import hail as hl

LENGTH, N_ROWS, N_COLS = 200, 60, 12
INTERVALS = [(1, 10), (10, 11), (11, 40), (60, 61), (70, 95), (100, 150), (190, 201)]
# A transition, transversions, an insertion, deletions, and what is neither.
ALLELES = {'A': ['G', 'C', 'T', 'AT', '*', '<DEL>'], 'AT': ['A', 'GT', 'AC', 'GC', 'ATT', '*']}


def generate(rng):
    rows = []
    for locus in sorted(rng.sample(range(1, LENGTH + 1), N_ROWS)):
        ref = rng.choice(['A', 'A', 'AT'])
        rows.append({'locus': locus, 'alleles': [ref, *rng.sample(ALLELES[ref], rng.choice([1, 1, 2, 4]))]})
    some = lambda x: None if rng.random() < 0.15 else x
    calls = []
    for r, row in enumerate(rows):
        # Hail 2 has a row only where there is a call. Some rows have one call, so that there are singletons.
        called = {rng.randrange(N_COLS)} | {c for c in range(N_COLS) if r % 3 and rng.random() < 0.3}
        for c in sorted(called):
            has = sorted(rng.sample(range(1, len(row['alleles'])), rng.randint(1, min(2, len(row['alleles']) - 1))))
            gt = [rng.randint(0, len(has)) for _ in range(rng.choice([1, 2, 2, 2, 2, 2]))]
            numbers = {'DP': some(rng.randrange(40)), 'GQ': some(rng.randrange(100))}
            calls.append({'row': r, 'col': c, 'LGT': some(pack(sorted(gt))), 'LA': [0, *has], **numbers})
    blocks = []
    for c in range(N_COLS):
        start = rng.randint(1, 20)
        # The last interval has no block.
        while start < 190:
            length = min(rng.choice([1, 2, 5, 20, 40]), 190 - start)
            numbers = {'DP': some(rng.randrange(40)), 'GQ': some(rng.randrange(100)), 'MIN_DP': 7}
            blocks.append({'col': c, 'start': start, 'length': length, **numbers})
            start += length + rng.choice([0, 0, 1, 10])
    intervals = [{'start': start, 'end': end} for start, end in INTERVALS]
    return {'length': LENGTH, 'n_cols': N_COLS, 'rows': rows, 'calls': calls, 'blocks': blocks, 'intervals': intervals}


def pack(alleles):
    """An unphased call, as Hail packs it."""
    if len(alleles) == 1:
        return alleles[0] << 3 | 1 << 1
    j, k = alleles
    return (k * (k + 1) // 2 + j) << 3 | 2 << 1


def unpack(packed):
    if packed is None:
        return None
    if packed >> 1 & 3 == 1:
        return hl.Call([packed >> 3])
    pairs = [(j, k) for k in range(4) for j in range(k + 1)]
    return hl.Call(list(pairs[packed >> 3]))


def locus(position):
    return hl.Locus('chr1', position, 'GRCh38')


def vds(data):
    sample = lambda c: f's{c:02}'
    numbers = lambda x, names: {name: x[name] for name in names}
    calls = [
        {
            'locus': locus(row['locus']),
            'alleles': row['alleles'],
            's': sample(x['col']),
            'LGT': unpack(x['LGT']),
            **numbers(x, ['LA', 'DP', 'GQ']),
        }
        for x in data['calls']
        for row in [data['rows'][x['row']]]
    ]
    blocks = [
        {'locus': locus(x['start']), 's': sample(x['col']), 'LEN': x['length'], **numbers(x, ['DP', 'GQ', 'MIN_DP'])}
        for x in data['blocks']
    ]
    i, s = hl.tint32, hl.tstr
    key = {'locus': hl.tlocus('GRCh38')}
    calls = hl.Table.parallelize(
        calls, hl.tstruct(**key, alleles=hl.tarray(s), s=s, LGT=hl.tcall, LA=hl.tarray(i), DP=i, GQ=i)
    ).to_matrix_table(['locus', 'alleles'], ['s'])
    blocks = hl.Table.parallelize(blocks, hl.tstruct(**key, s=s, LEN=i, DP=i, GQ=i, MIN_DP=i))
    blocks = blocks.to_matrix_table(['locus'], ['s']).annotate_rows(ref_allele='A')
    blocks = blocks.annotate_entries(END=blocks.locus.position + blocks.LEN - 1)
    return hl.vds.VariantDataset(blocks, calls)


def named(result, tuples):
    """The outputs by name, with a name for each threshold of a tuple."""
    values = {name: value for name, value in result.items() if name not in tuples}
    for name, (prefix, thresholds) in tuples.items():
        values |= {f'{prefix}_{x}': value for x, value in zip(thresholds, result[name], strict=True)}
    return values


def main():
    hl.init(quiet=True, master='local[2]', log=tempfile.mktemp())
    data = generate(random.Random(0))
    dataset = vds(data)
    depths = (0, 1, 10, 20, 30)
    result = hl.vds.sample_qc(dataset).order_by('s').collect()
    assert len(result) == N_COLS
    tuples = {'bases_over_gq_threshold': ('gq', (0, 20, 60)), 'bases_over_dp_threshold': ('dp', depths)}
    data['sample_qc'] = [named(row, tuples) for row in result]
    intervals = [{'interval': hl.Interval(locus(start), locus(end))} for start, end in INTERVALS]
    of_loci = hl.tstruct(interval=hl.tinterval(hl.tlocus('GRCh38')))
    table = hl.Table.parallelize(intervals, of_loci, key='interval')
    qualities = (0, 10, 20)
    tuples = {
        'bases_over_gq_threshold': ('gq', qualities),
        'fraction_over_gq_threshold': ('part_gq', qualities),
        'bases_over_dp_threshold': ('dp', depths),
        'fraction_over_dp_threshold': ('part_dp', depths),
    }
    result = hl.vds.interval_coverage(dataset, table).localize_entries('e', 'c').collect()
    assert len(result) == len(INTERVALS)
    # A list for each interval, with what each sample has in it.
    data['interval_coverage'] = [[named(entry, tuples) for entry in row.e] for row in result]
    lines = (f'  {json.dumps(k)}: {json.dumps(v)}' for k, v in data.items())
    Path(__file__).with_name('sparse_methods.json').write_text('{\n' + ',\n'.join(lines) + '\n}\n')


if __name__ == '__main__':
    main()
