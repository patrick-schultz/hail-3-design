"""compare.py DIR: fail unless Hail 2 and the prototype, on both formats, gave the same results."""

import json
import math
import sys

import pipelines

for pipeline in pipelines.ALL:
    old, *both = (
        json.load(open(f"{sys.argv[1]}/{system}-{pipeline.__name__}.json"))
        for system in ("hail2", "parquet", "vortex")
    )
    for new in both:
        # A result is a list of keys, each with a number.
        assert [key for key, _ in old] == [key for key, _ in new], pipeline.__name__
        furthest = max(abs(a - b) for (_, a), (_, b) in zip(old, new, strict=True))
        assert math.isclose(furthest, 0, abs_tol=1e-12), f"{pipeline.__name__}: {furthest}"
    print(f"{pipeline.__name__}: {len(old)} equal results")
