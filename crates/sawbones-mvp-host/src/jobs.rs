//! Job handles (`job-N`): one allocator for every kind of job the bench
//! starts, so two stores (operator requests, captures) never hand out the
//! same handle.
//!
//! A handle is `job-` and a number from 1, written with no leading zero. The
//! number is never reused within one run of the daemon. **The counter is
//! not persisted**: a restart starts again at `job-1`, the same follow-up
//! the intent journal's counters have.

/// The prefix of a job handle.
pub const PREFIX: &str = "job-";

/// The longest number a handle may carry (digits).
const MAX_DIGITS: usize = 18;

/// The allocator of job numbers.
#[derive(Debug, Clone, Default)]
pub struct JobIds {
    last: u64,
}

impl JobIds {
    /// An allocator whose first number is 1.
    #[must_use]
    pub const fn new() -> Self {
        JobIds { last: 0 }
    }

    /// An allocator whose first number is above `start`. A daemon seeds it
    /// at a random start so a handle kept from an earlier run (in a journal
    /// receipt) does not name a new job, as plan ids do.
    #[must_use]
    pub const fn starting_after(start: u64) -> Self {
        JobIds { last: start }
    }

    /// The next job number. Never returns a number it returned before. (Named `allocate`, not `next`: clippy rejects an inherent `next` as a confusable `Iterator::next`.)
    pub fn allocate(&mut self) -> u64 {
        self.last = self.last.saturating_add(1);
        self.last
    }

    /// The handle text for job number `n`: `job-N`.
    #[must_use]
    pub fn handle(n: u64) -> String {
        format!("{PREFIX}{n}")
    }
}

/// The number in a job handle, strictly: `job-` and 1 to 18 digits with no
/// leading zero and nothing before or after. `job-0`, `job-07`, `job-`,
/// `Job-1` and `job-1 ` have none.
#[must_use]
pub fn job_number(handle: &str) -> Option<u64> {
    let digits = handle.strip_prefix(PREFIX)?;
    if digits.is_empty()
        || digits.len() > MAX_DIGITS
        || digits.starts_with('0')
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_start_at_one_and_never_repeat() {
        let mut ids = JobIds::new();
        let a = ids.allocate();
        let b = ids.allocate();
        assert_eq!((a, b), (1, 2));
        assert_eq!(JobIds::handle(b), "job-2");
    }

    #[test]
    fn a_handle_parses_only_in_its_one_spelling() {
        assert_eq!(job_number("job-7"), Some(7));
        assert_eq!(job_number("job-10"), Some(10));
        for bad in [
            "job-0",
            "job-07",
            "job-",
            "Job-1",
            "job-1 ",
            " job-1",
            "job--1",
            "job-+1",
            "job-1a",
            "rd-1",
            "job-1234567890123456789",
        ] {
            assert_eq!(job_number(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_handle_round_trips() {
        let mut ids = JobIds::new();
        for _ in 0..30 {
            let n = ids.allocate();
            assert_eq!(job_number(&JobIds::handle(n)), Some(n));
        }
    }
}
