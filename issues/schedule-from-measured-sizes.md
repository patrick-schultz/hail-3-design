# Decide whether to schedule an action in steps, from measured sizes

Decides: `docs/modules/schedule.html#schedule-in-steps-decision`
Blocked by: `issues/dense-joins-in-the-prototype.md`

## The question

`schedule` makes every choice before anything runs.
For a computed frame it works from a bound, and after a filter or a group the bound can be far above what is there.
So a frame that is small in fact can still be planned as a join over the entries, and cuts after a filter can be uneven.

The candidate (`docs/modules/schedule.html#schedule-in-steps`) is to schedule what is left of an action after each materialized frame, from the frame's exact sizes, as `engine` already does after a reordering (`docs/modules/engine.html#design-detail`).
It may also materialize a frame only to measure it.
It is worth building only if bounds are often wrong in the pipelines users run, and if a materialization costs less than the join or the read it saves.

## Steps

1. Go through the canaries and the stress-test scorecard (`docs/topics/walkthroughs.html`) for choices that rest on a bound: a Compact, Group or Lookup whose bound passes `max_small`, and cuts placed after a filter on values.
   For each, write the plan from the bound and the plan from the exact size, and say whether the frame is materialized anyway.
2. In the prototype, generalize the second scheduling step of a reordering in `engine` to any materialized frame, which `Metadata` describes like a stored input.
3. Add a law to the `engine` suite: an action run in steps gives the same output as one planned once, on generated actions with frames on both sides of `max_small`.
   Break the stepping once to see the law fail.
4. On generated data, run a filter on a large table followed by a Lookup into what is left, both ways: as a join, and as a value after measuring.
   Find the sizes at which each wins, and what the extra write and read cost.
5. Check on DataFusion 56.0.0 whether exact row counts declared by our scans reach its choice of join side (`docs/topics/datafusion-delegation.html`).

## Done when

The block `docs/modules/schedule.html#schedule-in-steps-decision` is closed with the measurements of step 4 behind it, and `docs/topics/optimizations.html#opt-7` says what was decided.
