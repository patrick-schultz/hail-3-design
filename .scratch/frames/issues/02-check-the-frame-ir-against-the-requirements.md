# Check the frame IR against the requirements

Status: needs-triage

The frame IR was walked through entry maps, row and column aggregates, lookups, joins, scans and the matrix product.
It has not been checked against the full inventory in `docs/background/hail-query-ir-requirements.md` or the stress tests in `docs/background/hail-ir-stress-test.md`.

Known gaps to start from:

- the dimension constructors not yet specified: flatten (`entries()`), concatenate (`union_rows`, `union_cols`), and whether a sort is a Group (`docs/modules/frames.html#dimension-constructors`);
- `key_by` and `order_by` in the Hail 2 translation table (`docs/modules/hail2.html`);
- the `hl.vds` methods that expose where runs start (`docs/topics/continuous-dimensions.html#risks`);
- whether Hail 2 guards every entry expression on a filtered entry (`docs/modules/hail2.html#risks`);
- the flagship statistical methods, which were never checked against any version of the design.

Done when each requirement has a frame-IR reading or is listed as a gap on the page it concerns.
