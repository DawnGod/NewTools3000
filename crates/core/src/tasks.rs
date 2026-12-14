use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, atomic::{AtomicBool, AtomicU64, Ordering}};
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Receiver, Sender, unbounded};

#[derive(Debug, Clone)]
pub enum CoreEvent {
    TaskStarted { id: u64, name: String },
    TaskProgress { id: u64, fraction: f32, message: String },
    TaskFinished { id: u64 },
    TaskCancelled { id: u64 },
    TaskFailed { id: u64, message: String },
}

#[derive(Clone)]
pub struct TaskContext {
    id: u64,
    cancelled: Arc<AtomicBool>,
    events: Sender<CoreEvent>,
}

impl TaskContext {
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn checkpoint(&self) -> Result<(), TaskCancelled> {
        if self.is_cancelled() { Err(TaskCancelled) } else { Ok(()) }
    }

    pub fn report_progress(&self, fraction: f32, message: impl Into<String>) {
        let _ = self.events.send(CoreEvent::TaskProgress {
            id: self.id,
            fraction: fraction.clamp(0.0, 1.0),
            message: message.into(),
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskCancelled;

pub struct TaskHandle {
    id: u64,
    cancelled: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TaskHandle {
    pub fn id(&self) -> u64 { self.id }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn join(mut self) -> thread::Result<()> {
        match self.thread.take() {
            Some(thread) => thread.join(),
            None => Ok(()),
        }
    }
}

impl Drop for TaskHandle {
    fn drop(&mut self) {
        // Dropping a task handle requests cancellation without blocking the UI thread.
        self.cancel();
    }
}

pub struct CoreRuntime {
    events: Sender<CoreEvent>,
    receiver: Receiver<CoreEvent>,
    next_task_id: AtomicU64,
}

impl Default for CoreRuntime {
    fn default() -> Self { Self::new() }
}

impl CoreRuntime {
    pub fn new() -> Self {
        let (events, receiver) = unbounded();
        Self { events, receiver, next_task_id: AtomicU64::new(1) }
    }

    pub fn events(&self) -> Receiver<CoreEvent> {
        self.receiver.clone()
    }

    /// Publish a completion or error produced by an externally managed worker.
    /// External workers use task id 0 so the UI can consume them through the same event stream.
    pub fn report_external(&self, message: impl Into<String>) {
        let _ = self.events.send(CoreEvent::TaskProgress {
            id: 0,
            fraction: 1.0,
            message: message.into(),
        });
    }

    pub fn spawn<F>(&self, name: impl Into<String>, operation: F) -> TaskHandle
    where
        F: FnOnce(TaskContext) + Send + 'static,
    {
        let id = self.next_task_id.fetch_add(1, Ordering::Relaxed);
        let name = name.into();
        let cancelled = Arc::new(AtomicBool::new(false));
        let context = TaskContext {
            id,
            cancelled: cancelled.clone(),
            events: self.events.clone(),
        };
        let events = self.events.clone();
        let _ = events.send(CoreEvent::TaskStarted { id, name });
        let worker_cancelled = cancelled.clone();
        let thread = thread::Builder::new()
            .name(format!("newtools-task-{id}"))
            .spawn(move || {
                match catch_unwind(AssertUnwindSafe(|| operation(context))) {
                    Ok(()) if worker_cancelled.load(Ordering::Acquire) => {
                        let _ = events.send(CoreEvent::TaskCancelled { id });
                    }
                    Ok(()) => { let _ = events.send(CoreEvent::TaskFinished { id }); }
                    Err(payload) => {
                        let message = payload.downcast_ref::<&str>().copied()
                            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                            .unwrap_or("Task panicked");
                        let _ = events.send(CoreEvent::TaskFailed { id, message: message.to_owned() });
                    }
                }
            })
            .expect("failed to spawn background task");
        TaskHandle { id, cancelled, thread: Some(thread) }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_emits_lifecycle_and_progress_events() {
        let runtime = CoreRuntime::new();
        let events = runtime.events();
        let task = runtime.spawn("unit-test", |context| {
            context.report_progress(0.5, "halfway");
            context.report_progress(1.0, "done");
        });
        task.join().unwrap();

        let received: Vec<_> = events.try_iter().collect();
        assert!(matches!(received.first(), Some(CoreEvent::TaskStarted { name, .. }) if name == "unit-test"));
        assert!(received.iter().any(|event| matches!(event, CoreEvent::TaskProgress { fraction, message, .. } if *fraction == 0.5 && message == "halfway")));
        assert!(matches!(received.last(), Some(CoreEvent::TaskFinished { .. })));
    }

    #[test]
    fn cancellation_checkpoint_observes_cancel_request() {
        let runtime = CoreRuntime::new();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let task = runtime.spawn("cancel-test", move |context| {
            started_tx.send(()).unwrap();
            while !context.is_cancelled() {
                thread::yield_now();
            }
            assert!(context.checkpoint().is_err());
        });
        started_rx.recv().unwrap();
        task.cancel();
        task.join().unwrap();
    }
}
