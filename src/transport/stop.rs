use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone)]
pub struct Stop {
    own: Option<Arc<AtomicBool>>,
    runtime: Option<Arc<AtomicBool>>,
}

impl Stop {
    pub fn cancellable() -> Stop {
        Stop { own: Some(Arc::new(AtomicBool::new(false))), runtime: None }
    }

    pub fn never() -> Stop {
        Stop { own: None, runtime: None }
    }

    pub(crate) fn with_runtime(own: Option<Arc<AtomicBool>>, runtime: &Arc<AtomicBool>) -> Stop {
        Stop { own, runtime: Some(Arc::clone(runtime)) }
    }

    pub fn cancel(&self) {
        if let Some(own) = &self.own {
            own.store(true, Ordering::SeqCst);
        }
    }

    pub fn stopped(&self) -> bool {
        [&self.own, &self.runtime].into_iter().flatten().any(|flag| flag.load(Ordering::SeqCst))
    }

    pub(crate) fn can_stop(&self) -> bool {
        self.own.is_some() || self.runtime.is_some()
    }
}
