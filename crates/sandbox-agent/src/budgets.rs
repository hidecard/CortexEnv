//! Agent budgets: step / wall-time / model-call / token / repair limits.
//!
//! Every budget is enforced in the ReAct loop and fails closed: when a
//! budget is exhausted the run ends with a typed terminal error
//! ([`ReActError::BudgetExhausted`](crate::react::ReActError::BudgetExhausted)),
//! never with a silent stop or a fabricated final answer.
//!
//! Token use is estimated, not metered: one token ≈ four characters of
//! model output plus tool feedback. The estimate is a guardrail against
//! runaway loops, not a billing meter — the provider's own count, when
//! available, is authoritative.

use std::time::{Duration, Instant};
use thiserror::Error;

/// Hard ceiling for steps in one agent run (also the `ReActConfig` cap).
pub const MAX_AGENT_STEPS: usize = 10;

/// Which budget ran out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetKind {
    /// Maximum number of sandbox executions.
    Steps,
    /// Maximum wall-clock time for the whole run.
    WallTime,
    /// Maximum number of model calls.
    ModelCalls,
    /// Maximum estimated tokens (model output + tool feedback).
    Tokens,
    /// Maximum repair executions after a failed execution.
    Repairs,
}

impl std::fmt::Display for BudgetKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Steps => "step budget",
            Self::WallTime => "wall-time budget",
            Self::ModelCalls => "model-call budget",
            Self::Tokens => "token budget",
            Self::Repairs => "repair budget",
        })
    }
}

/// Error returned when budget configuration is invalid.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum BudgetError {
    /// A budget value is outside its supported range.
    #[error("invalid agent budget: {0}")]
    Invalid(&'static str),
}

/// Agent budgets. All values are validated on construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentBudgets {
    /// Maximum sandbox executions per run (1..=MAX_AGENT_STEPS).
    pub max_steps: usize,
    /// Maximum wall-clock time for the whole run.
    pub max_wall_time: Duration,
    /// Maximum model calls per run.
    pub max_model_calls: usize,
    /// Maximum estimated tokens (model output + tool feedback).
    pub max_tokens_estimated: usize,
    /// Maximum repair executions after failed executions.
    pub max_repairs: usize,
}

impl AgentBudgets {
    /// Build budgets from explicit values, failing closed on bad input.
    pub fn new(
        max_steps: usize,
        max_wall_time: Duration,
        max_model_calls: usize,
        max_tokens_estimated: usize,
        max_repairs: usize,
    ) -> Result<Self, BudgetError> {
        if !(1..=MAX_AGENT_STEPS).contains(&max_steps) {
            return Err(BudgetError::Invalid("max_steps must be 1..=10"));
        }
        if max_wall_time.is_zero() || max_wall_time > Duration::from_secs(3600) {
            return Err(BudgetError::Invalid("max_wall_time must be 1s..=3600s"));
        }
        if max_model_calls == 0 || max_model_calls > 100 {
            return Err(BudgetError::Invalid("max_model_calls must be 1..=100"));
        }
        if max_tokens_estimated == 0 || max_tokens_estimated > 1_000_000 {
            return Err(BudgetError::Invalid(
                "max_tokens_estimated must be 1..=1_000_000",
            ));
        }
        if max_repairs > 10 {
            return Err(BudgetError::Invalid("max_repairs must be 0..=10"));
        }
        Ok(Self {
            max_steps,
            max_wall_time,
            max_model_calls,
            max_tokens_estimated,
            max_repairs,
        })
    }

    /// Read budgets from the environment, falling back to defaults for
    /// variables that are unset. A set-but-unparseable variable fails
    /// closed instead of silently using the default.
    ///
    /// - `CORTEXENV_AGENT_MAX_STEPS` (default 3)
    /// - `CORTEXENV_AGENT_MAX_WALL_MS` (default 300_000)
    /// - `CORTEXENV_AGENT_MAX_MODEL_CALLS` (default 12)
    /// - `CORTEXENV_AGENT_MAX_TOKENS` (default 32_000)
    /// - `CORTEXENV_AGENT_MAX_REPAIRS` (default 2)
    pub fn from_env() -> Result<Self, BudgetError> {
        let parse = |name: &str| -> Result<Option<u64>, BudgetError> {
            match std::env::var(name) {
                Ok(raw) => raw
                    .trim()
                    .parse::<u64>()
                    .map(Some)
                    .map_err(|_| BudgetError::Invalid("unparseable budget variable")),
                Err(std::env::VarError::NotPresent) => Ok(None),
                Err(_) => Err(BudgetError::Invalid("unreadable budget variable")),
            }
        };
        let max_steps = parse("CORTEXENV_AGENT_MAX_STEPS")?
            .map(|v| usize::try_from(v).unwrap_or(usize::MAX))
            .unwrap_or(3);
        let wall_ms = parse("CORTEXENV_AGENT_MAX_WALL_MS")?.unwrap_or(300_000);
        let max_model_calls = parse("CORTEXENV_AGENT_MAX_MODEL_CALLS")?
            .map(|v| usize::try_from(v).unwrap_or(usize::MAX))
            .unwrap_or(12);
        let max_tokens = parse("CORTEXENV_AGENT_MAX_TOKENS")?
            .map(|v| usize::try_from(v).unwrap_or(usize::MAX))
            .unwrap_or(32_000);
        let max_repairs = parse("CORTEXENV_AGENT_MAX_REPAIRS")?
            .map(|v| usize::try_from(v).unwrap_or(usize::MAX))
            .unwrap_or(2);
        Self::new(
            max_steps,
            Duration::from_millis(wall_ms),
            max_model_calls,
            max_tokens,
            max_repairs,
        )
    }
}

impl Default for AgentBudgets {
    fn default() -> Self {
        Self {
            max_steps: 3,
            max_wall_time: Duration::from_secs(300),
            max_model_calls: 12,
            max_tokens_estimated: 32_000,
            max_repairs: 2,
        }
    }
}

/// Rough token estimate: one token per four characters.
pub fn estimate_tokens(chars: usize) -> usize {
    chars.div_ceil(4)
}

/// Live tracker for one agent run.
#[derive(Debug)]
pub struct BudgetTracker {
    budgets: AgentBudgets,
    started: Instant,
    steps: usize,
    model_calls: usize,
    tokens_estimated: usize,
    repairs: usize,
}

impl BudgetTracker {
    /// Start tracking against the given budgets.
    pub fn new(budgets: AgentBudgets) -> Self {
        Self {
            budgets,
            started: Instant::now(),
            steps: 0,
            model_calls: 0,
            tokens_estimated: 0,
            repairs: 0,
        }
    }

    /// The budgets being enforced.
    pub fn budgets(&self) -> &AgentBudgets {
        &self.budgets
    }

    /// Executions performed so far.
    pub fn steps(&self) -> usize {
        self.steps
    }

    /// Model calls made so far.
    pub fn model_calls(&self) -> usize {
        self.model_calls
    }

    /// Estimated tokens consumed so far.
    pub fn tokens_estimated(&self) -> usize {
        self.tokens_estimated
    }

    /// Repair executions used so far.
    pub fn repairs(&self) -> usize {
        self.repairs
    }

    /// Wall-clock time elapsed since the run started.
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// First exhausted budget, if any (wall time is checked on every call).
    pub fn exhausted(&self) -> Option<BudgetKind> {
        if self.started.elapsed() >= self.budgets.max_wall_time {
            return Some(BudgetKind::WallTime);
        }
        if self.steps >= self.budgets.max_steps {
            return Some(BudgetKind::Steps);
        }
        self.exhausted_non_step()
    }

    /// First exhausted budget other than steps. The step budget is
    /// enforced at execution dispatch (so the final model call after
    /// the last permitted execution is always allowed); model calls
    /// and feedback only spend the wall-time / model-call / token /
    /// repair budgets.
    pub fn exhausted_non_step(&self) -> Option<BudgetKind> {
        if self.started.elapsed() >= self.budgets.max_wall_time {
            return Some(BudgetKind::WallTime);
        }
        if self.model_calls >= self.budgets.max_model_calls {
            return Some(BudgetKind::ModelCalls);
        }
        if self.tokens_estimated >= self.budgets.max_tokens_estimated {
            return Some(BudgetKind::Tokens);
        }
        if self.repairs > self.budgets.max_repairs {
            return Some(BudgetKind::Repairs);
        }
        None
    }

    /// Record one model call and its output size. Returns the exhausted
    /// budget, if the call pushed the run over a limit (step budget
    /// excluded — see [`BudgetTracker::exhausted_non_step`]).
    pub fn record_model_call(&mut self, output_chars: usize) -> Option<BudgetKind> {
        self.model_calls += 1;
        self.tokens_estimated += estimate_tokens(output_chars);
        self.exhausted_non_step()
    }

    /// Record tool-feedback text fed back to the model (counts toward the
    /// token estimate). Returns the exhausted budget, if any (step
    /// budget excluded — see [`BudgetTracker::exhausted_non_step`]).
    pub fn record_feedback(&mut self, feedback_chars: usize) -> Option<BudgetKind> {
        self.tokens_estimated += estimate_tokens(feedback_chars);
        self.exhausted_non_step()
    }

    /// Record one sandbox execution. Returns the exhausted budget, if the
    /// run has no executions left.
    pub fn record_execution(&mut self) -> Option<BudgetKind> {
        self.steps += 1;
        self.exhausted()
    }

    /// Record one repair execution (an execution that follows a failed
    /// one). Returns the exhausted budget once repairs run out.
    pub fn record_repair(&mut self) -> Option<BudgetKind> {
        self.repairs += 1;
        if self.repairs > self.budgets.max_repairs {
            return Some(BudgetKind::Repairs);
        }
        self.exhausted()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_within_valid_ranges() {
        let budgets = AgentBudgets::default();
        assert_eq!(budgets.max_steps, 3);
        assert_eq!(budgets.max_repairs, 2);
        assert!(AgentBudgets::new(3, Duration::from_secs(60), 5, 1000, 1).is_ok());
    }

    #[test]
    fn invalid_budgets_fail_closed() {
        assert!(AgentBudgets::new(0, Duration::from_secs(60), 5, 1000, 1).is_err());
        assert!(AgentBudgets::new(11, Duration::from_secs(60), 5, 1000, 1).is_err());
        assert!(AgentBudgets::new(3, Duration::ZERO, 5, 1000, 1).is_err());
        assert!(AgentBudgets::new(3, Duration::from_secs(60), 0, 1000, 1).is_err());
        assert!(AgentBudgets::new(3, Duration::from_secs(60), 5, 0, 1).is_err());
        assert!(AgentBudgets::new(3, Duration::from_secs(60), 5, 1000, 11).is_err());
    }

    #[test]
    fn tracker_reports_each_budget_kind() {
        let mut tracker =
            BudgetTracker::new(AgentBudgets::new(1, Duration::from_secs(3600), 1, 10, 0).unwrap());
        assert_eq!(tracker.exhausted(), None);
        assert_eq!(tracker.record_execution(), Some(BudgetKind::Steps));
        let mut tracker = BudgetTracker::new(
            AgentBudgets::new(10, Duration::from_secs(3600), 1, 1_000_000, 0).unwrap(),
        );
        assert_eq!(tracker.record_model_call(4), Some(BudgetKind::ModelCalls));
        let mut tracker = BudgetTracker::new(
            AgentBudgets::new(10, Duration::from_secs(3600), 100, 4, 0).unwrap(),
        );
        assert_eq!(tracker.record_model_call(16), Some(BudgetKind::Tokens));
        let mut tracker = BudgetTracker::new(
            AgentBudgets::new(10, Duration::from_secs(3600), 100, 1_000_000, 0).unwrap(),
        );
        assert_eq!(tracker.record_repair(), Some(BudgetKind::Repairs));
    }

    #[test]
    fn step_budget_does_not_block_model_calls_or_feedback() {
        // The step budget is enforced at execution dispatch, so the
        // final model call after the last execution is always allowed.
        let mut tracker = BudgetTracker::new(
            AgentBudgets::new(1, Duration::from_secs(3600), 100, 1_000_000, 2).unwrap(),
        );
        assert_eq!(tracker.record_execution(), Some(BudgetKind::Steps));
        assert_eq!(tracker.exhausted_non_step(), None);
        assert_eq!(tracker.record_model_call(10), None);
        assert_eq!(tracker.record_feedback(10), None);
    }

    #[test]
    fn zero_wall_time_budget_is_exhausted_immediately() {
        // A zero wall-time budget cannot be constructed through `new`
        // (it fails closed), but a tracker built from a 1ms budget that
        // has already elapsed reports WallTime.
        let tracker = BudgetTracker::new(
            AgentBudgets::new(10, Duration::from_millis(1), 100, 1_000_000, 2).unwrap(),
        );
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(tracker.exhausted(), Some(BudgetKind::WallTime));
    }

    #[test]
    fn token_estimate_is_four_chars_per_token() {
        assert_eq!(estimate_tokens(0), 0);
        assert_eq!(estimate_tokens(4), 1);
        assert_eq!(estimate_tokens(5), 2);
        assert_eq!(estimate_tokens(400), 100);
    }
}
