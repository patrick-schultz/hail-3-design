//! Shell scripts stand in for workers. Those of Python are tested in `python/tests`.

use std::time::Duration;

use datafusion::object_store::path::Path;
use tokio::runtime::Runtime;
use tokio::time::{sleep, timeout};

use super::stored::engine;
use crate::distributed::processes::Processes;
use crate::distributed::{Executor, Task, TaskError, TaskOutput};

fn task(partition: usize) -> Task {
    Task {
        store: "memory:///".into(),
        stage: Path::from("no such stage"),
        partition,
        attempt: 0,
    }
}

fn workers(count: usize, script: &str) -> Processes {
    Processes::new(count, "sh".into(), vec!["-c".into(), script.into()])
}

/// Answers with its process number.
const PROCESS: &str = r#"while read task; do echo "{\"Ok\":{\"bytes\":[$$]}}"; done"#;

#[test]
fn a_process_is_kept_for_the_next_task() {
    Runtime::new().unwrap().block_on(async {
        let workers = workers(2, PROCESS);
        let first = workers.run(&task(0)).await.unwrap();
        assert_eq!(workers.run(&task(1)).await.unwrap(), first);
    });
}

#[test]
fn a_worker_that_died_when_idle_gets_no_task() {
    Runtime::new().unwrap().block_on(async {
        let workers = workers(1, r#"read task; echo '{"Ok":{"bytes":[1]}}'"#);
        for _ in 0..2 {
            workers.run(&task(0)).await.unwrap();
            sleep(Duration::from_millis(200)).await;
        }
    });
}

#[test]
fn no_more_tasks_run_than_there_are_workers() {
    Runtime::new().unwrap().block_on(async {
        let workers = workers(2, &format!("sleep 0.1; {PROCESS}"));
        let tasks: Vec<_> = (0..6).map(task).collect();
        let ran = futures::future::join_all(tasks.iter().map(|task| workers.run(task))).await;
        let mut processes: Vec<_> = ran.into_iter().map(|ran| ran.unwrap().bytes).collect();
        processes.sort_unstable();
        processes.dedup();
        assert_eq!(processes.len(), 2);
    });
}

#[test]
fn a_worker_that_dies_with_a_task_is_lost() {
    Runtime::new().unwrap().block_on(async {
        for (script, why) in [
            ("read task; kill -9 $$", "signal: 9"),
            ("exit 3", "status: 3"),
        ] {
            let error = workers(1, script).run(&task(0)).await.unwrap_err();
            assert!(matches!(&error, TaskError::Lost(_)), "{error:?}");
            assert!(error.to_string().contains(why), "{error}");
        }
    });
}

#[test]
fn an_error_is_not_a_lost_worker() {
    Runtime::new().unwrap().block_on(async {
        let scripts = [
            (
                r#"read task; echo '{"Err":"no such row"}'; read task"#,
                "no such row",
            ),
            (
                "read task; echo hello; read task",
                "answered a task with \"hello\"",
            ),
        ];
        for (script, why) in scripts {
            let error = workers(1, script).run(&task(0)).await.unwrap_err();
            assert!(matches!(&error, TaskError::Failed(_)), "{error:?}");
            assert!(error.to_string().contains(why), "{error}");
        }
        let missing = Processes::new(1, "/no/such/program".into(), vec![]);
        let error = missing.run(&task(0)).await.unwrap_err();
        assert!(matches!(&error, TaskError::Failed(_)), "{error:?}");
        assert!(error.to_string().contains("/no/such/program"), "{error}");
    });
}

/// An answer to a task that was given up on must not be taken for that of the next one.
#[test]
fn a_task_given_up_on_does_not_answer_the_next() {
    Runtime::new().unwrap().block_on(async {
        // The first task takes long, and each answer has the number of its partition.
        let script = r#"while read task; do
            n=${task#*partition\":}; n=${n%%,*}
            [ $n = 7 ] && sleep 0.3
            echo "{\"Ok\":{\"bytes\":[$n]}}"
        done"#;
        let workers = workers(1, script);
        let given_up = timeout(Duration::from_millis(100), workers.run(&task(7))).await;
        assert!(given_up.is_err());
        sleep(Duration::from_millis(300)).await;
        let next = workers.run(&task(8)).await.unwrap();
        assert_eq!(next, TaskOutput { bytes: vec![8] });
    });
}

#[test]
fn a_worker_answers_what_is_not_a_task() {
    Runtime::new().unwrap().block_on(async {
        let engine = engine(1, 1);
        let answer = engine.answer("hello").await;
        assert!(answer.contains("not a task"), "{answer}");
        let answer = engine
            .answer(&serde_json::to_string(&task(0)).unwrap())
            .await;
        assert!(answer.starts_with(r#"{"Err":"#), "{answer}");
        assert!(answer.contains("no such stage"), "{answer}");
    });
}
