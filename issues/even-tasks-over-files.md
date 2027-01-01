# Give every task of a scan about the same work

A scan of a small dataset can have tasks with nothing to read, next to tasks with twice their share.

## The problem

DataFusion cuts the files of a scan into ranges of bytes, one for each partition (`repartition_file_scans`).
A row group of a Parquet file cannot be cut, and goes to the range that it starts in.
So when there are about as many row groups as partitions, one range can have two of them and the next none.

`python/examples/one_query.py` showed it: with four files and four partitions, some tasks read two files’ worth and others nothing.
It turns the setting off, which gives a task for each file.

The prototype leaves the setting on, so small datasets run with uneven tasks.
Only scans that have to keep their ranges are protected from it (`docs/modules/df_ext.html`).
A large dataset has many row groups for each task, so it should matter less there, which is not measured.

## Steps

1. Count the rows that each task reads, for Parquet and for Vortex, with fewer, as many, and many more files than partitions.
2. Time a dense pipeline with the setting on and off for each of these.
3. Choose between the setting, and partitions that we make ourselves from whole row groups.
   `schedule` already plans to cut tasks by stored bytes (`docs/modules/schedule.html#cut-by-bytes`), so what is chosen here should lead there.

## Done when

- No task of a scan is empty while another has two row groups.
- `python/examples/one_query.py` needs no settings to show one task for each file.
- If DataFusion no longer cuts the files, the reason is on `docs/topics/datafusion-delegation.html`.
