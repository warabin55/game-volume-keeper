//! Bounded FIFO of requests for exact Windows playback sessions.
//! Capture is still serialized per game by the caller.

use std::collections::VecDeque;

const MAX_QUEUED: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Request {
    pub(crate) path: String,
    pub(crate) pid: u32,
    pub(crate) key: String,
    pub(crate) hotkey: bool,
    pub(crate) session_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PushResult {
    Queued,
    Duplicate,
    Full,
}

#[derive(Default)]
pub(crate) struct Queue {
    requests: VecDeque<Request>,
}

impl Queue {
    pub(crate) fn push(&mut self, request: Request) -> PushResult {
        if let Some(existing) = self.requests.iter_mut().find(|existing| {
            existing.path == request.path
                && existing.pid == request.pid
                && existing.key == request.key
        }) {
            // A later hotkey press wants foreground feedback on the queued work.
            existing.hotkey |= request.hotkey;
            existing.session_only |= request.session_only;
            return PushResult::Duplicate;
        }
        if self.requests.len() >= MAX_QUEUED {
            return PushResult::Full;
        }
        self.requests.push_back(request);
        PushResult::Queued
    }

    pub(crate) fn has_path(&self, path: &str) -> bool {
        self.requests.iter().any(|request| request.path == path)
    }

    pub(crate) fn take_ready(&mut self, ready: impl FnMut(&Request) -> bool) -> Option<Request> {
        let index = self.requests.iter().position(ready)?;
        self.requests.remove(index)
    }

    pub(crate) fn narrow_scope(&mut self, mut restrict: impl FnMut(&Request) -> bool) {
        for request in &mut self.requests {
            if !request.session_only && restrict(request) {
                request.session_only = true;
            }
        }
    }

    pub(crate) fn retain(&mut self, keep: impl FnMut(&Request) -> bool) {
        self.requests.retain(keep);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(path: &str, pid: u32, key: &str) -> Request {
        Request {
            path: path.into(),
            pid,
            key: key.into(),
            hotkey: false,
            session_only: false,
        }
    }

    #[test]
    fn blocked_game_never_delays_other_games_or_reorders_its_own_requests() {
        let mut queue = Queue::default();
        let first = request("same.exe", 3, "first");
        let second = request("same.exe", 4, "second");
        let other = request("other.exe", 5, "other");
        for req in [&first, &second, &other] {
            assert_eq!(queue.push(req.clone()), PushResult::Queued);
        }
        assert_eq!(queue.take_ready(|r| r.path != "same.exe"), Some(other));
        assert_eq!(queue.take_ready(|r| r.path != "same.exe"), None);
        assert_eq!(queue.take_ready(|_| true), Some(first));
        assert_eq!(queue.take_ready(|_| true), Some(second));
        assert_eq!(queue.take_ready(|_| true), None);
    }

    #[test]
    fn deduplicates_exact_identity_without_moving_queue_position() {
        let mut queue = Queue::default();
        let mut first = request("game.exe", 3, "a");
        let same_pid_other_output = request("game.exe", 3, "b");
        let same_key_other_pid = request("game.exe", 4, "a");
        assert_eq!(queue.push(first.clone()), PushResult::Queued);
        assert_eq!(
            queue.push(same_pid_other_output.clone()),
            PushResult::Queued
        );
        assert_eq!(queue.push(same_key_other_pid.clone()), PushResult::Queued);
        first.hotkey = true;
        assert_eq!(queue.push(first.clone()), PushResult::Duplicate);
        assert_eq!(queue.take_ready(|_| true), Some(first));
        assert_eq!(queue.take_ready(|_| true), Some(same_pid_other_output));
        assert_eq!(queue.take_ready(|_| true), Some(same_key_other_pid));
        assert_eq!(queue.take_ready(|_| true), None);
    }

    #[test]
    fn capacity_rejects_new_work_without_dropping_existing_or_substituting_stale_keys() {
        let mut queue = Queue::default();
        for pid in 1..=MAX_QUEUED as u32 {
            assert_eq!(
                queue.push(request("game.exe", pid, &pid.to_string())),
                PushResult::Queued
            );
        }
        assert_eq!(
            queue.push(request("game.exe", 1, "1")),
            PushResult::Duplicate
        );
        let extra = request("other.exe", 999, "new");
        assert_eq!(queue.push(extra.clone()), PushResult::Full);
        queue.retain(|req| req.key != "1");
        assert_eq!(queue.push(extra.clone()), PushResult::Queued);
        for pid in 2..=MAX_QUEUED as u32 {
            assert_eq!(
                queue.take_ready(|_| true),
                Some(request("game.exe", pid, &pid.to_string()))
            );
        }
        assert_eq!(queue.take_ready(|_| true), Some(extra));
        assert_eq!(queue.take_ready(|_| true), None);
    }
}
