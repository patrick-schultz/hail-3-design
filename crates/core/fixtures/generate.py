"""Write scalar_functions.json: what Hail 2 returns for each scalar function on edge values.

    JAVA_HOME=<a JDK> uv run --no-project --python 3.11 --with hail==0.2.139 --with setuptools \
        python crates/core/fixtures/generate.py

Floats are written as strings, so that NaN, infinities and -0.0 survive JSON. A call is written as
the int32 Hail packs it into. A result of "raises" stands for an error.
"""

import itertools
import json
import operator
import tempfile
from pathlib import Path

import hail as hl
from hail.genetics.allele_type import AlleleType
from hail.methods.qc import _qc_allele_type

NAN, INF = float('nan'), float('inf')
FLOATS = [None, 0.0, -0.0, 1.5, -2.25, NAN, INF, -INF]
VALUES = {
    'bool': [None, True, False],
    'int32': [None, 0, 1, -1, 2, -7, 2**31 - 1, -(2**31)],
    'int64': [None, 0, 1, -1, 2, -7, 2**63 - 1, -(2**63)],
    'float32': FLOATS,
    'float64': FLOATS,
    'str': [None, '', 'a', 'b', 'EUR'],
    'call': [
        None,
        hl.Call([]),
        hl.Call([0]),
        hl.Call([3]),
        hl.Call([0, 0]),
        hl.Call([0, 1]),
        hl.Call([1, 1]),
        hl.Call([2, 5]),
        hl.Call([0, 200]),
        hl.Call([0, 0], phased=True),
        hl.Call([1, 0], phased=True),
        hl.Call([0, 1], phased=True),
        hl.Call([4, 2], phased=True),
    ],
    'array<int32>': [None, [], [None], [5], [5, None, 7]],
}
BASES = [None, 'A', 'G', 'T', 'AT', 'ATT', 'GT', 'GC', 'CTT', '', '*', '.', '<DEL>', 'A[1:5[', 'x']
# Where a function needs more than each edge value by itself: the values of each argument.
ARGUMENTS = {
    'lgt_to_gt': [VALUES['call'], [None, [], [0], [0, 3], [0, None], [0, 2, 1], [0, 5, 4, 3, 2, 1]]],
    'allele_kinds': [[None, [], *([a, b] for a in BASES for b in BASES), ['A', 'G', 'C', 'AT', '*']]],
    'n_singletons': [VALUES['call'], [None, [], [1, 1], [0, 1, 1, 2, 1, 1], [9, None, 2, 1, 1]]],
    'n_of_kind': [VALUES['call'], [None, [], ['ref', 'ti'], ['ref', 'ti', 'tv', None, 'ti', 'ti']], [None, 'ti', 'tv']],
}
ARGUMENTS['n_singletons_of_kind'] = [*ARGUMENTS['n_singletons'], *ARGUMENTS['n_of_kind'][1:]]
NUMERIC = ['int32', 'int64', 'float32', 'float64']
INTEGER = ['int32', 'int64']

KINDS = {
    AlleleType.TRANSITION: 'ti',
    AlleleType.TRANSVERSION: 'tv',
    AlleleType.INSERTION: 'ins',
    AlleleType.DELETION: 'del',
    AlleleType.STAR: 'star',
    AlleleType.SYMBOLIC: 'symbolic',
    AlleleType.MNP: 'mnp',
    AlleleType.COMPLEX: 'complex',
    AlleleType.UNKNOWN: 'other',
}


def allele_kinds(alleles):
    names = hl.literal({int(kind): name for kind, name in KINDS.items()})
    kinds = alleles[1:].map(lambda allele: names.get(_qc_allele_type(alleles[0], allele)))
    return hl.if_else(hl.len(alleles) == 0, hl.empty_array('str'), hl.array(['ref']).extend(kinds))


def count_alleles(call, counted, *others):
    """How many alleles hl.vds.sample_qc counts. Its lists always have the allele, so [] is ours, which is NA."""
    is_counted = lambda allele: hl.rbind(allele, lambda allele: (allele != 0) & counted(allele))
    count = hl.sum(hl.range(0, call.ploidy).map(lambda i: is_counted(call[i])))
    return hl.or_missing(hl.all(*(hl.is_defined(x) for x in (call, *others))), count)


def at(array, i):
    return hl.or_missing(i < hl.len(array), array[i])


both = lambda types: [(t, t) for t in types]
OPERATORS = {
    '+': (operator.add, both(NUMERIC)),
    '-': (operator.sub, both(NUMERIC)),
    '*': (operator.mul, both(NUMERIC)),
    '/': (operator.truediv, both(NUMERIC)),
    '//': (operator.floordiv, both(INTEGER)),
    '==': (operator.eq, both([*NUMERIC, 'bool', 'str', 'call'])),
    '!=': (operator.ne, both([*NUMERIC, 'bool', 'str', 'call'])),
    '<': (operator.lt, both(NUMERIC)),
    '<=': (operator.le, both(NUMERIC)),
    '>': (operator.gt, both(NUMERIC)),
    '>=': (operator.ge, both(NUMERIC)),
    '&': (operator.and_, [('bool', 'bool')]),
    '|': (operator.or_, [('bool', 'bool')]),
    '~': (operator.invert, [('bool',)]),
    'is_defined': (hl.is_defined, [(t,) for t in VALUES]),
    'coalesce': (hl.coalesce, both(VALUES)),
    'sqrt': (hl.sqrt, [('float64',)]),
    'to_int64': (hl.int64, [(t,) for t in INTEGER]),
    'to_float64': (hl.float64, [(t,) for t in NUMERIC]),
    'len': (hl.len, [('array<int32>',)]),
    '[]': (operator.getitem, [('array<int32>', 'int32')]),
    'n_alt_alleles': (lambda c: c.n_alt_alleles(), [('call',)]),
    'is_het': (lambda c: c.is_het(), [('call',)]),
    'is_hom_var': (lambda c: c.is_hom_var(), [('call',)]),
    'lgt_to_gt': (hl.vds.lgt_to_gt, [('call', 'array<int32>')]),
    'allele_kinds': (allele_kinds, [('array<str>',)]),
    'n_singletons': (
        lambda c, ac: count_alleles(c, lambda a: at(ac, a) == 1, ac),
        [('call', 'array<int64>')],
    ),
    'n_singletons_of_kind': (
        lambda c, ac, kinds, kind: count_alleles(c, lambda a: (at(ac, a) == 1) & (at(kinds, a) == kind), ac, kinds, kind),
        [('call', 'array<int64>', 'array<str>', 'str')],
    ),
    'n_of_kind': (
        lambda c, kinds, kind: count_alleles(c, lambda a: at(kinds, a) == kind, kinds, kind),
        [('call', 'array<str>', 'str')],
    ),
}


def may_raise(name, args):
    if None in args:
        return False
    if name == 'lgt_to_gt':
        call, local = args
        is_there = lambda allele: allele < len(local) and local[allele] is not None
        return call.is_non_ref() and not all(map(is_there, call.alleles))
    if name == '//':
        return args[1] == 0
    return name == '[]' and not -len(args[0]) <= args[1] < len(args[0])


def pack(call):
    """The int32 Hail 2 packs a call into (Call.scala)."""
    alleles = list(call.alleles)
    if len(alleles) < 2:
        index = sum(alleles)
    else:
        j, k = alleles
        if call.phased:
            k = j + k
        elif j > k:
            j, k = k, j
        index = k * (k + 1) // 2 + j
    return index << 3 | len(alleles) << 1 | call.phased


def encode(value):
    if value is None or isinstance(value, (bool, int, str)):
        return value
    if isinstance(value, float):
        return repr(value)
    if isinstance(value, hl.Call):
        return pack(value)
    return [encode(x) for x in value]


def run(function, types, cases):
    dtype = hl.ttuple(*map(hl.dtype, types))
    results = hl.literal(cases, hl.tarray(dtype)).map(lambda t: function(*(t[i] for i in range(len(types)))))
    return results.dtype.element_type, hl.eval(results)


def main():
    hl.init(quiet=True, log=tempfile.mktemp(suffix='.log'), master='local[1]')
    fixtures = []
    for name, (function, signatures) in OPERATORS.items():
        for types in signatures:
            values = ARGUMENTS.get(name) or [VALUES[t] for t in types]
            cases = list(itertools.product(*values))
            safe = [case for case in cases if not may_raise(name, case)]
            result_type, results = run(function, types, safe)
            rows = [[encode(list(args)), encode(result)] for args, result in zip(safe, results)]
            for args in cases:
                if may_raise(name, args):
                    try:
                        rows.append([encode(list(args)), encode(run(function, types, [args])[1][0])])
                    except Exception:
                        rows.append([encode(list(args)), 'raises'])
            fixtures.append({'function': name, 'args': types, 'result': str(result_type), 'cases': rows})
    body = ',\n'.join(json.dumps(fixture) for fixture in fixtures)
    Path(__file__).with_name('scalar_functions.json').write_text(f'[\n{body}\n]\n')


if __name__ == '__main__':
    main()
