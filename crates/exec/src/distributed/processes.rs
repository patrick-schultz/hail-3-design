//! Workers that are processes on this machine.
//!
//! The driver starts each one with the same command, and talks to it through its standard input and
//! output. A task is a line of JSON, and so is the answer. A worker ends when its input does, so it
//! does not outlive its driver.
//!
//! Not built yet: workers on other machines.

use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use datafusion::common::{DataFusionError, Result, exec_datafusion_err};
use hail_core::tiles;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Semaphore;

use super::{Executor, Task, TaskError, TaskOutput, Worker};

/// Processes that run one task at a time, and are kept for the next one. A process is started when a
/// task finds none idle, and killed if the run stops waiting for its task.
#[derive(Debug)]
pub struct Processes {
    program: String,
    args: Vec<String>,
    count: usize,
    /// One permit for each task that may run, also when several actions run at once.
    permits: Semaphore,
    idle: Mutex<Vec<Process>>,
    /// How many threads each multiplies with.
    threads: usize,
}

impl Processes {
    /// At most `count` processes. Each reads tasks and writes what [`answer`] makes of them. They share the
    /// cores that this process may use, or the threads it is told to multiply with.
    pub fn new(count: usize, program: String, args: Vec<String>) -> Processes {
        let threads = tiles::threads() / count.max(1);
        Processes {
            program,
            args,
            count,
            permits: Semaphore::new(count),
            idle: Mutex::default(),
            threads: threads.max(1),
        }
    }

    fn idle(&self) -> MutexGuard<'_, Vec<Process>> {
        self.idle.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// An idle worker, unless each of them has died since its last task.
    fn waiting(&self) -> Option<Process> {
        let mut idle = self.idle();
        while let Some(mut worker) = idle.pop() {
            if matches!(worker.process.try_wait(), Ok(None)) {
                return Some(worker);
            }
        }
        None
    }

    fn start(&self) -> Result<Process> {
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // A worker whose run is cancelled is dropped with its task.
            .kill_on_drop(true)
            .env(tiles::THREADS, self.threads.to_string())
            // An interrupt from the terminal is for the driver alone.
            .process_group(0);
        let failed = |why| exec_datafusion_err!("cannot start a worker, {}: {why}", self.program);
        let mut process = command.spawn().map_err(|error| failed(error.to_string()))?;
        let (Some(tasks), Some(answers)) = (process.stdin.take(), process.stdout.take()) else {
            return Err(failed("it has no pipes".into()));
        };
        Ok(Process {
            process,
            tasks,
            answers: BufReader::new(answers).lines(),
        })
    }
}

#[async_trait]
impl Executor for Processes {
    fn workers(&self) -> usize {
        self.count
    }

    async fn run(&self, task: &Task) -> Result<TaskOutput, TaskError> {
        let permit = self.permits.acquire().await;
        let _permit = permit.map_err(|error| DataFusionError::External(Box::new(error)))?;
        let mut worker = match self.waiting() {
            Some(worker) => worker,
            None => self.start()?,
        };
        let line = worker.ask(task).await?;
        let answer: Result<TaskOutput, String> = serde_json::from_str(&line)
            .map_err(|_| exec_datafusion_err!("a worker answered a task with {line:?}"))?;
        self.idle().push(worker);
        Ok(answer.map_err(DataFusionError::Execution)?)
    }
}

#[derive(Debug)]
struct Process {
    process: Child,
    tasks: ChildStdin,
    answers: Lines<BufReader<ChildStdout>>,
}

impl Process {
    async fn ask(&mut self, task: &Task) -> Result<String, TaskError> {
        let mut line =
            serde_json::to_string(task).map_err(|error| DataFusionError::External(error.into()))?;
        line.push('\n');
        // If it has died, there is no answer either.
        let _ = self.tasks.write_all(line.as_bytes()).await;
        match self.answers.next_line().await {
            Ok(Some(answer)) => Ok(answer),
            _ => Err(TaskError::Lost(match self.process.wait().await {
                Ok(status) => format!("it ended with {status}"),
                Err(error) => error.to_string(),
            })),
        }
    }
}

/// What a worker does with a line it reads: the line to write back.
pub async fn answer(line: &str, worker: Arc<Worker>) -> String {
    let answer: Result<TaskOutput, String> = match serde_json::from_str::<Task>(line) {
        Ok(task) => {
            let run = async move { worker.run(&task).await };
            // A task of its own, since a panic is an answer too: the plan would panic again.
            match tokio::spawn(run).await {
                Ok(result) => result.map_err(|error| error.to_string()),
                Err(panic) => Err(panic.to_string()),
            }
        }
        Err(error) => Err(format!("{line:?} is not a task: {error}")),
    };
    serde_json::to_string(&answer).unwrap_or_else(|error| error.to_string())
}
