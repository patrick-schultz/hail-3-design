# Make the test that ends stopped workers reliable

`test_workers_end_with_their_driver` in `python/tests/test_workers.py` fails now and then.
It failed in 2 of 5 runs of the whole suite, and in 2 of 8 runs by itself.

## The problem

The test stops both workers with `SIGSTOP`, waits a second, interrupts the driver, and expects both workers to be killed.
When it fails, one of them is still alive ten seconds later.

A worker is killed when the run gives up on its task, and one without a task is kept for the next run (`crates/exec/src/distributed/processes.rs`).
The test assumes that each stopped worker has a task or is given one.
That does not hold if the last task left is with the other worker, because then nothing is left to give out.
The worker that was kept is stopped, so it does not end.

This is the likely cause, and it is not confirmed: ten interrupts from a separate script all ended both workers.
If it is right, the test is wrong and the workers are not.

## Steps

1. Make the failure happen every time: stop one worker while it has the last task and the other while it has none, and interrupt the driver.
2. If the idle worker is the one that survives, change the test so that both workers are sure to have a task when the interrupt comes.
   Add a check that a worker without a task survives an interrupt and answers the next task.
3. If it is the other one, a cancelled task leaves its worker running, and `processes.rs` has to be fixed.

## Done when

The cause is known, and the test passes 50 times in a row, also straight after a build.
