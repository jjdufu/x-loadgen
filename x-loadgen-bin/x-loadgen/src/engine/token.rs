//! Single-flight access-token refresh with soft/hard expiry separation and backoff.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use tokio::sync::Notify;

/// Cached access token with separate soft-refresh and hard-expiry instants.
#[derive(Debug, Clone)]
pub struct CachedToken {
    pub value: String,
    pub refresh_at: Instant,
    pub hard_expires_at: Instant,
}

/// Failure to obtain an access token.
#[derive(Debug, Clone, thiserror::Error)]
#[error("token refresh failed: {0}")]
pub struct TokenError(pub String);

/// Async refresh callback. Implementations must not themselves serialize callers;
/// [`TokenBroker`] provides single-flight.
pub type RefreshFn =
    std::sync::Arc<dyn Fn() -> BoxFuture<'static, Result<CachedToken, TokenError>> + Send + Sync>;

/// Shares one in-flight refresh among concurrent request tasks.
///
/// Inside `[refresh_at, hard_expires_at)` (the soft-expiry window), only one
/// caller performs the refresh outside the mutex while concurrent callers keep
/// reusing the not-yet-hard-expired token without blocking.
pub struct TokenBroker {
    refresh: RefreshFn,
    state: Mutex<BrokerState>,
    notify: Notify,
    max_backoff: Duration,
}

struct BrokerState {
    cached: Option<CachedToken>,
    refreshing: bool,
    generation: u64,
    backoff: Duration,
    retry_after: Option<Instant>,
    refresh_count: u64,
}

/// Resets `refreshing = false` and wakes hard-expired waiters if the refreshing
/// future is cancelled before completing.
struct RefreshGuard<'a> {
    broker: &'a TokenBroker,
    armed: bool,
}

impl Drop for RefreshGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self.broker.lock_state();
            state.refreshing = false;
            drop(state);
            self.broker.notify.notify_waiters();
        }
    }
}

enum GetDecision {
    Immediate(String),
    Refresh {
        generation: u64,
        fallback: Option<(String, Instant)>,
    },
    Wait,
    Backoff,
}

impl TokenBroker {
    /// Create a broker. The first [`TokenBroker::get`] will refresh immediately.
    #[must_use]
    pub fn new(refresh: RefreshFn) -> Self {
        Self::with_backoff(refresh, Duration::from_secs(5))
    }

    /// Create a broker with a custom backoff ceiling (used by tests).
    #[must_use]
    pub fn with_backoff(refresh: RefreshFn, max_backoff: Duration) -> Self {
        Self {
            refresh,
            state: Mutex::new(BrokerState {
                cached: None,
                refreshing: false,
                generation: 0,
                backoff: Duration::from_millis(50),
                retry_after: None,
                refresh_count: 0,
            }),
            notify: Notify::new(),
            max_backoff,
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, BrokerState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// How many times the refresh callback has completed (success or failure).
    #[must_use]
    pub fn refresh_count(&self) -> u64 {
        self.lock_state().refresh_count
    }

    /// Return a valid token, refreshing at most once at a time.
    ///
    /// # Errors
    ///
    /// Returns [`TokenError`] when no cached token is usable and refresh failed
    /// or is delayed by backoff. The caller should record `error_class=token_refresh`
    /// and keep running.
    pub async fn get(&self) -> Result<String, TokenError> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);

            let decision = {
                let mut state = self.lock_state();
                let now = Instant::now();
                let in_backoff = state.retry_after.is_some_and(|until| now < until);

                if let Some(token) = state.cached.as_ref()
                    && now < token.refresh_at
                {
                    GetDecision::Immediate(token.value.clone())
                } else if let Some(token) = state.cached.as_ref()
                    && now < token.hard_expires_at
                {
                    if state.refreshing || in_backoff {
                        GetDecision::Immediate(token.value.clone())
                    } else {
                        let fallback = (token.value.clone(), token.hard_expires_at);
                        state.refreshing = true;
                        GetDecision::Refresh {
                            generation: state.generation,
                            fallback: Some(fallback),
                        }
                    }
                } else if state.refreshing {
                    // Register waiter while still holding the lock so a concurrent
                    // `notify_waiters()` cannot be missed.
                    notified.as_mut().enable();
                    GetDecision::Wait
                } else if in_backoff {
                    GetDecision::Backoff
                } else {
                    state.refreshing = true;
                    GetDecision::Refresh {
                        generation: state.generation,
                        fallback: None,
                    }
                }
            };

            match decision {
                GetDecision::Immediate(value) => return Ok(value),
                GetDecision::Backoff => {
                    return Err(TokenError(
                        "token refresh backing off after a previous failure".into(),
                    ));
                }
                GetDecision::Wait => {
                    notified.await;
                }
                GetDecision::Refresh {
                    generation,
                    fallback,
                } => {
                    return self.execute_refresh(generation, fallback).await;
                }
            }
        }
    }

    async fn execute_refresh(
        &self,
        generation: u64,
        fallback: Option<(String, Instant)>,
    ) -> Result<String, TokenError> {
        let mut guard = RefreshGuard {
            broker: self,
            armed: true,
        };
        let refresh = std::sync::Arc::clone(&self.refresh);
        let result = refresh().await;

        let outcome = {
            let mut state = self.lock_state();
            guard.armed = false;
            state.refreshing = false;
            state.refresh_count = state.refresh_count.saturating_add(1);
            match result {
                Ok(token) => {
                    state.backoff = Duration::from_millis(50);
                    state.retry_after = None;
                    let value = token.value.clone();
                    if state.generation == generation {
                        state.cached = Some(token);
                    }
                    Ok(value)
                }
                Err(err) => {
                    let backoff = state.backoff;
                    let now = Instant::now();
                    state.retry_after = Some(now + backoff);
                    state.backoff = (backoff * 2).min(self.max_backoff);
                    if let Some((old_value, hard_expires_at)) = fallback
                        && state.generation == generation
                        && now < hard_expires_at
                    {
                        // Keep the still-valid token cached on transient soft-refresh errors.
                        Ok(old_value)
                    } else {
                        if state
                            .cached
                            .as_ref()
                            .is_some_and(|c| now >= c.hard_expires_at)
                        {
                            state.cached = None;
                        }
                        Err(err)
                    }
                }
            }
        };
        self.notify.notify_waiters();
        outcome
    }

    /// Drop `token` from the cache (e.g. after the gateway answered 401) so the
    /// next [`TokenBroker::get`] refreshes. A newer cached token is kept.
    pub fn invalidate(&self, token: &str) {
        let mut state = self.lock_state();
        if state
            .cached
            .as_ref()
            .is_some_and(|cached| cached.value == token)
        {
            state.cached = None;
            state.generation = state.generation.wrapping_add(1);
        }
    }
}

/// Build a boxed refresh future from an async closure.
pub fn box_refresh<F, Fut>(func: F) -> RefreshFn
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<CachedToken, TokenError>> + Send + 'static,
{
    std::sync::Arc::new(move || Box::pin(func()))
}
