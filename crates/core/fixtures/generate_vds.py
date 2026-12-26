"""Write to_dense_mt.json: what Hail 2 returns for hl.vds.to_dense_mt on generated data, and the relatedness
of the samples of the result.

    JAVA_HOME=<a JDK> uv run --no-project --python 3.11 --with hail==0.2.139 --with setuptools \
        python crates/core/fixtures/generate_vds.py

A call is written as the int32 Hail packs it into. An entry that is filtered is written as null.
"""

import json
import random
import tempfile
from pathlib import Path

import hail as hl

LENGTH, N_ROWS, N_COLS = 200, 60, 12


def generate(rng):
    keys = sorted({(rng.randint(1, LENGTH), rng.choice('CGT')) for _ in range(N_ROWS)})
    rows = [{'locus': locus, 'alt': alt, 'group': rng.choice(['a', 'b', 'c'])} for locus, alt in keys]
    # No row of this group has a call, and no block covers one, in the last column.
    rows[0]['group'] = rows[1]['group'] = 'alone'
    last = N_COLS - 1
    # Hail 2 has a row only where there is a call.
    called = [{rng.randrange(last)} | {c for c in range(N_COLS) if rng.random() < 0.2} for _ in rows]
    called[0].discard(last)
    called[1].discard(last)
    some = lambda x: None if rng.random() < 0.25 else x
    calls = [
        {
            'row': r,
            'col': c,
            'LGT': some(rng.choice([4, 12, 20])),
            'DP': some(rng.randrange(40)),
            'GQ': some(rng.randrange(100)),
            'PID': some(rng.choice(['x', 'y'])),
        }
        for r in range(len(rows))
        for c in sorted(called[r])
    ]
    blocks = []
    for c in range(N_COLS):
        start = 1 if c < 2 else rng.randint(1, 20)
        start = max(start, rows[1]['locus'] + 1) if c == last else start
        while start <= LENGTH:
            length = min(rng.choice([1, 2, 5, 20, 40]), LENGTH - start + 1)
            block = {'col': c, 'start': start, 'length': length}
            blocks.append({**block, 'DP': some(rng.randrange(40)), 'GQ': some(rng.randrange(100)), 'MIN_DP': 7})
            start += length + rng.choice([0, 0, 1, 10])
    return {'length': LENGTH, 'n_cols': N_COLS, 'rows': rows, 'calls': calls, 'blocks': blocks}


def vds(data):
    locus = lambda position: hl.Locus('chr1', position, 'GRCh38')
    sample = lambda c: f's{c:02}'
    call = lambda packed: None if packed is None else hl.Call([[0, 0], [0, 1], [1, 1]][packed >> 3])
    calls = [
        {
            'locus': locus(row['locus']),
            'alleles': ['A', row['alt']],
            's': sample(x['col']),
            'LGT': call(x['LGT']),
            **{name: x[name] for name in ('DP', 'GQ', 'PID')},
        }
        for x in data['calls']
        for row in [data['rows'][x['row']]]
    ]
    blocks = [
        {'locus': locus(x['start']), 's': sample(x['col']), 'LEN': x['length'], **{k: x[k] for k in ('DP', 'GQ', 'MIN_DP')}}
        for x in data['blocks']
    ]
    i, s = hl.tint32, hl.tstr
    key = {'locus': hl.tlocus('GRCh38')}
    calls = hl.Table.parallelize(
        calls, hl.tstruct(**key, alleles=hl.tarray(s), s=s, LGT=hl.tcall, DP=i, GQ=i, PID=s)
    ).to_matrix_table(['locus', 'alleles'], ['s'])
    blocks = hl.Table.parallelize(blocks, hl.tstruct(**key, s=s, LEN=i, DP=i, GQ=i, MIN_DP=i))
    blocks = blocks.to_matrix_table(['locus'], ['s']).annotate_rows(ref_allele='A')
    return hl.vds.VariantDataset(blocks, calls)


def statistics(mt):
    return {
        'n': hl.agg.count(),
        'called': hl.agg.count_where(hl.is_defined(mt.LGT)),
        'deep': hl.agg.filter(mt.DP > 20, hl.agg.count()),
        'dp': hl.agg.sum(mt.DP),
    }


def main():
    hl.init(quiet=True, master='local[2]', log=tempfile.mktemp())
    data = generate(random.Random(0))
    mt = hl.vds.to_dense_mt(vds(data))
    groups = hl.dict([((row['locus'], row['alt']), row['group']) for row in data['rows']])
    mt = mt.annotate_rows(group=groups[(mt.locus.position, mt.alleles[1])])
    # A filtered entry stays one, whatever a new field is.
    mt = mt.annotate_entries(one=1)
    fields = ['LGT', 'DP', 'GQ', 'PID', 'one']
    grouped = mt.group_rows_by(mt.group).aggregate(n=hl.agg.count())
    grouped = grouped.annotate_rows(cells=hl.agg.count(), total=hl.agg.sum(grouped.n))
    data['entries'] = [
        [None if entry is None else [entry[name] for name in fields] for entry in row]
        for row in mt.localize_entries('e', 'c').e.collect()
    ]
    names = list(statistics(mt))
    data['by_row'] = [[x[name] for name in names] for x in mt.select_rows(**statistics(mt)).rows().collect()]
    data['by_col'] = [[x[name] for name in names] for x in mt.select_cols(**statistics(mt)).cols().collect()]
    data['by_group'] = [[x.group, x.cells, x.total] for x in grouped.rows().collect()]
    data['relatedness'] = hl.genetic_relatedness_matrix(mt.LGT).to_numpy().tolist()
    lines = (f'  {json.dumps(k)}: {json.dumps(v, default=pack)}' for k, v in data.items())
    Path(__file__).with_name('to_dense_mt.json').write_text('{\n' + ',\n'.join(lines) + '\n}\n')


def pack(call):
    """An unphased diploid call, as Hail packs it."""
    j, k = call.alleles
    return (k * (k + 1) // 2 + j) << 3 | 2 << 1


if __name__ == '__main__':
    main()
