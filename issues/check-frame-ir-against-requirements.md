# Check the frame IR against the requirements

The frame IR was walked through entry maps, row and column aggregates, lookups, joins, scans and the matrix product.
It has not been checked against the full inventory in `docs/background/hail-query-ir-requirements.md` or the stress tests in `docs/background/hail-ir-stress-test.md`.

Known gaps to start from:

- `Table.multi_way_zip_join`;
- `key_by()` with no fields, which drops the key and keeps the order;
- the `hl.vds` methods that expose where runs start (`docs/topics/continuous-dimensions.html#risks`);
- whether Hail 2 guards every entry expression on a filtered entry (`docs/modules/hail2.html#risks`);
- the statistical methods that are not on `docs/topics/statistical-methods.html`. `king` and `identity_by_descent` look like the products of PC-Relate, and `poisson_regression_rows` like logistic regression; `linear_mixed_model`, `impute_sex` and `balding_nichols_model` have not been looked at.

Done when each requirement has a frame-IR reading or is listed as a gap on the page it concerns.
