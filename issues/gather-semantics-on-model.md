# Gather the semantic statements onto the `model` page

The model is the specification every suite compares against, but the statements that define what a query means sit with the modules that implement them:

- fills and how they combine, on `docs/modules/combine.html`;
- the rules for continuous dimensions, on `docs/topics/continuous-dimensions.html`;
- the aggregator laws, on `docs/modules/aggregators.html`;
- what Hail 2's filtered entries mean, on `docs/modules/hail2.html`.

To do:

1. Collect these on `docs/modules/model.html` as its specification, each stated once.
2. Complete the list of exceptions to "at most one correct result" (`docs/modules/model.html#correct-result`): go through the aggregators and the Hail 2 methods for choices left unspecified, and say whether a random function with a fixed seed is one.
3. Leave on the other pages only how the module implements the statement, with a link to it.

Done when a reader can learn what any frame evaluates to from the `model` page and `docs/modules/frames.html` alone.
