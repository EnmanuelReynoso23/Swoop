//! Shared control signals between the agent, the input monitor and the UI.
//!
//! * **Stop**: the Stop button, Esc twice or the global shortcut cancels the task at once.
//! * **Takeover**: when the person moves the physical mouse, the agent pauses and
//!   resumes once they have been idle for a moment. The person always wins.
//! * **Confirmation**: a pending decision on a sensitive action, answered by the UI
//!   (approve/deny) or by a single Esc (deny).
//!
//! The executor records when *it* is moving the mouse or typing, so the monitor can
//! tell synthetic input apart from the person's.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::sync::{oneshot, watch};

pub struct Control {
    cancel: watch::Sender<bool>,
    paused: watch::Sender<bool>,
    task_active: watch::Sender<bool>,
    agent_input_until: Mutex<Instant>,
    agent_cursor: Mutex<Option<(i32, i32)>>,
    decision: Mutex<Option<oneshot::Sender<bool>>>,
}

impl Default for Control {
    fn default() -> Self {
        Self {
            cancel: watch::Sender::new(false),
            paused: watch::Sender::new(false),
            task_active: watch::Sender::new(false),
            agent_input_until: Mutex::new(Instant::now()),
            agent_cursor: Mutex::new(None),
            decision: Mutex::new(None),
        }
    }
}

impl Control {
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self::default())
    }

    // ---- task lifecycle ------------------------------------------------

    pub fn begin_task(&self) {
        self.cancel.send_replace(false);
        self.paused.send_replace(false);
        self.task_active.send_replace(true);
    }

    pub fn end_task(&self) {
        self.task_active.send_replace(false);
        self.paused.send_replace(false);
        self.resolve_decision(false);
    }

    pub fn is_task_active(&self) -> bool {
        *self.task_active.borrow()
    }

    // ---- stop ------------------------------------------------------------

    /// Stop the current task immediately.
    pub fn cancel(&self) {
        self.cancel.send_replace(true);
        self.paused.send_replace(false);
        self.resolve_decision(false);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.cancel.borrow()
    }

    /// Resolves once the task is cancelled.
    pub async fn cancelled(&self) {
        let mut rx = self.cancel.subscribe();
        let _ = rx.wait_for(|c| *c).await;
    }

    // ---- takeover --------------------------------------------------------

    pub fn pause(&self) {
        if self.is_task_active() && !self.is_cancelled() {
            self.paused.send_replace(true);
        }
    }

    pub fn resume(&self) {
        self.paused.send_replace(false);
    }

    pub fn is_paused(&self) -> bool {
        *self.paused.borrow()
    }

    /// Wait until not paused. Returns `false` if the task was cancelled meanwhile.
    pub async fn wait_while_paused(&self) -> bool {
        let mut rx = self.paused.subscribe();
        tokio::select! {
            _ = rx.wait_for(|p| !*p) => !self.is_cancelled(),
            _ = self.cancelled() => false,
        }
    }

    // ---- synthetic input bookkeeping -----------------------------------

    /// The executor is about to generate input lasting `duration`, ending at `cursor`.
    pub fn mark_agent_input(&self, duration: Duration, cursor: Option<(i32, i32)>) {
        let until = Instant::now() + duration + Duration::from_millis(150);
        let mut guard = self.agent_input_until.lock().unwrap();
        if until > *guard {
            *guard = until;
        }
        if cursor.is_some() {
            *self.agent_cursor.lock().unwrap() = cursor;
        }
    }

    pub fn agent_input_active(&self) -> bool {
        Instant::now() < *self.agent_input_until.lock().unwrap()
    }

    /// Where the agent last left the pointer.
    pub fn agent_cursor(&self) -> Option<(i32, i32)> {
        *self.agent_cursor.lock().unwrap()
    }

    // ---- confirmations ---------------------------------------------------

    /// Open a decision. Any previous pending one is denied.
    pub fn begin_decision(&self) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        if let Some(old) = self.decision.lock().unwrap().replace(tx) {
            let _ = old.send(false);
        }
        rx
    }

    pub fn decision_pending(&self) -> bool {
        self.decision.lock().unwrap().is_some()
    }

    /// Answer the pending decision. Returns whether one was pending.
    pub fn decide(&self, approve: bool) -> bool {
        self.resolve_decision(approve)
    }

    fn resolve_decision(&self, approve: bool) -> bool {
        match self.decision.lock().unwrap().take() {
            Some(tx) => {
                let _ = tx.send(approve);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancel_wakes_waiters_and_denies_decisions() {
        let c = Control::new();
        c.begin_task();
        let rx = c.begin_decision();
        let c2 = c.clone();
        let waiter = tokio::spawn(async move { c2.cancelled().await });
        c.cancel();
        waiter.await.unwrap();
        assert!(!rx.await.unwrap());
        assert!(!c.decision_pending());
    }

    #[tokio::test]
    async fn pause_blocks_until_resume() {
        let c = Control::new();
        c.begin_task();
        c.pause();
        assert!(c.is_paused());
        let c2 = c.clone();
        let h = tokio::spawn(async move { c2.wait_while_paused().await });
        tokio::task::yield_now().await;
        assert!(!h.is_finished());
        c.resume();
        assert!(h.await.unwrap());
    }

    #[tokio::test]
    async fn pause_ignored_without_task() {
        let c = Control::new();
        c.pause();
        assert!(!c.is_paused());
    }

    #[test]
    fn agent_input_window() {
        let c = Control::new();
        assert!(!c.agent_input_active());
        c.mark_agent_input(Duration::from_millis(200), Some((5, 5)));
        assert!(c.agent_input_active());
        assert_eq!(c.agent_cursor(), Some((5, 5)));
    }
}
