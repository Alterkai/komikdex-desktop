use std::sync::Arc;

/// Progress reported by the engine. The caller decides how to show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Warning(String),
    PageProcessed {
        done: usize,
        total: usize,
        file: String,
    },
    PageUploaded {
        done: usize,
        total: usize,
    },
    /// The upload rules changed on the server; pages are processed again.
    RulesChanged,
    Finalizing,
    /// The server is still building the chapter.
    Waiting,
}

pub type Events = Arc<dyn Fn(Event) + Send + Sync>;

pub fn no_events() -> Events {
    Arc::new(|_| {})
}
