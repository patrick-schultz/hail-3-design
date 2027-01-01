"""compare.py DIR: fail unless Hail 2 and the prototype, on both formats, gave the same results."""

import json
import math
import sys

import pipelines


def results(system, pipeline):
    return json.load(open(f"{sys.argv[1]}/{system}-{pipeline.__name__}.json"))


for pipeline in pipelines.ALL:
    old = results("hail2", pipeline)
    others = [results(system, pipeline) for system in ("parquet", "vortex")]
    if pipeline is pipelines.small_lookup:
        others.append(results("hail2", pipelines.small_lookup_in_a_dict))
    for new in others:
        # A row is a key, perhaps a gene, and a number.
        assert [row[:-1] for row in old] == [row[:-1] for row in new], pipeline.__name__
        furthest = max(abs(a[-1] - b[-1]) for a, b in zip(old, new, strict=True))
        assert math.isclose(furthest, 0, abs_tol=1e-12), f"{pipeline.__name__}: {furthest}"
    print(f"{pipeline.__name__}: {len(old)} equal results")
