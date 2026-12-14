//! The daemon's clock for quota auto-start. A subscription's usage window begins with the first request after the last
//! window ended, so an account nobody uses right after a reset starts its next window late. With the switch on, one
//! minimal request per account starts the next window as soon as the last one has reset.
//!
//! A pass looks at every account that holds no reset still ahead: a fresh usage reading says whether each window that
//! applies to the account's model is running (something of it is used and its reset is ahead). Where one is not, the
//! account is sent one request and read again, and the earliest reset ahead is held for it. One timer is armed for the
//! earliest reset held; a pass also runs when the clock starts and when the switch turns on. An account whose reading
//! names no reset ahead holds nothing and is looked at again by the next such pass: never by a timer of its own. One
//! whose reading or request fails is looked at once more a retry later, by a timer that looks at nothing but what is
//! retried; after a second failure it likewise holds nothing.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use mixdog_rt::CancellationToken;
use mixdog_rt::{Scope, Scoped};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::quota_resume_scheduler::{QUOTA_RESUME_RETRY_MS, ResumeClock, ResumeLog};

/// How long after a reset, and after a request, a provider may go on reporting the window as it was: the usage window's
/// own wait before it reads a reset window again (`USAGE_RESET_SETTLE_DELAY_MS`).
pub const QUOTA_START_SETTLE_MS: f64 = 2_000.0;
/// A failed account is looked at once more, this much later: a reset that passes while the machine is offline (asleep,
/// then awake before its network) is not lost until the next start.
pub const QUOTA_START_RETRY_MS: f64 = QUOTA_RESUME_RETRY_MS;
/// The longest one call into the host may take. A call past it fails its account, so one hung call cannot stall the
/// accounts behind it or the timer.
const HOST_CALL_BOUND: Duration = Duration::from_secs(120);

/// One account whose usage windows are kept running.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StartTarget {
    pub provider: String,
    pub account: String,
    /// The model the account is sent its request on; only the windows that apply to it count.
    pub model: String,
    /// The account pool `account` is one of. Two hosts that list one account of one pool list one quota: a pass sends
    /// it one request between them.
    pub pool: String,
}

/// One usage window of a reading, of those that apply to the target's model.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StartWindow {
    pub used_pct: Option<f64>,
    /// Epoch milliseconds.
    pub reset_at: Option<f64>,
}

/// What the scheduler asks of the daemon. The error text is what the log carries.
#[async_trait]
pub trait StartHost: Send + Sync {
    /// Every account to keep started now.
    async fn targets(&self) -> Result<Vec<StartTarget>, String>;
    /// A fresh, forced usage reading of the target's account: the windows that apply to its model.
    async fn windows(&self, target: &StartTarget) -> Result<Vec<StartWindow>, String>;
    /// One minimal request on the target's account.
    async fn ping(&self, target: &StartTarget) -> Result<(), String>;
}

/// Every window is in use: something of it is used and its reset is ahead.
fn running(windows: &[StartWindow], now: f64) -> bool {
    windows.iter().all(|window| window.used_pct.is_some_and(|used| used > 0.0) && window.reset_at.is_some_and(|reset| reset > now))
}

fn next_reset(windows: &[StartWindow], now: f64) -> Option<f64> {
    windows.iter().filter_map(|window| window.reset_at).filter(|reset| *reset > now).reduce(f64::min)
}

/// How a call into the host ended without its answer.
enum Early {
    /// The clock was stopped or the switch turned off: the pass is over.
    Ended,
    Failed(String),
}

struct Started {
    /// `pinged`; `running`; or `shared`, for an account whose pool account this pass had already sent its request.
    outcome: &'static str,
    /// The earliest reset ahead the last reading named.
    next: Option<f64>,
}

/// What a hold is of: a host's account list, or one of its accounts on the model it is sent its request on. An account
/// whose model changed holds nothing of the model before.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Key {
    List(usize),
    Account(usize, StartTarget),
}

impl Key {
    fn host(&self) -> usize {
        match self {
            Self::List(host) | Self::Account(host, _) => *host,
        }
    }
}

/// What started a pass.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Trigger {
    /// The clock's start, the switch turning or a tick: every account that holds nothing still ahead is looked at.
    Evaluation,
    /// The timer. A reset that passed is an evaluation; with retries alone due, only what is retried is looked at.
    Timer,
}

/// When an account is looked at next.
#[derive(Clone, Copy)]
struct Held {
    /// Epoch milliseconds: a reset and the settle after it, or the retry of a failure.
    due: f64,
    /// The one retry of a failure: failing again holds nothing.
    retry: bool,
}

/// The one pass state the timer and every public `tick()` share.
struct Pass {
    hosts: Vec<Arc<dyn StartHost>>,
    clock: Arc<dyn ResumeClock>,
    enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    log: ResumeLog,
    cancel: CancellationToken,
    /// Until when each account is left alone: the reset its windows run until, as its last reading named it, or the
    /// retry of its failure. An account not here is looked at by the next pass.
    held: Mutex<HashMap<Key, Held>>,
    /// The switch as the last pass read it.
    on: AtomicBool,
    /// Held by the pass in flight. A tick that finds one waits for it instead of starting another, so no account is
    /// sent two requests by two passes.
    in_flight: tokio::sync::Mutex<()>,
}

impl Pass {
    fn closed(&self) -> bool {
        self.cancel.is_cancelled()
    }

    fn held(&self) -> MutexGuard<'_, HashMap<Key, Held>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How long the one timer waits, or none when no account is held.
    fn arm(&self) -> Option<u64> {
        let due = self.held().values().map(|held| held.due).reduce(f64::min)?;
        Some((due - self.clock.now_ms()).max(0.0).ceil() as u64)
    }

    /// `key` failed. With `again` it is looked at once more a retry later, unless this was that retry; without, it
    /// holds nothing.
    fn failed(&self, key: Key, again: bool, what: &str, error: &str) {
        let retry = {
            let mut held = self.held();
            let retry = (again && !held.get(&key).is_some_and(|held| held.retry)).then(|| self.clock.now_ms() + QUOTA_START_RETRY_MS);
            match retry {
                Some(due) => held.insert(key, Held { due, retry: true }),
                None => held.remove(&key),
            };
            retry
        };
        let retry = retry.map_or_else(|| "none".to_owned(), |due| format!("{due:.0}"));
        (self.log)(&format!("quota start failed {what} retry={retry}: {error}"));
    }

    /// One call into the host under the clock's token and [`HOST_CALL_BOUND`].
    async fn bounded<T>(&self, what: &str, work: impl Future<Output = Result<T, String>>) -> Result<T, Early> {
        let scope = Scope::new().cancel(&self.cancel).deadline(Some(Instant::now() + HOST_CALL_BOUND));
        match scope.run(work).await {
            Scoped::Done(Ok(out)) => Ok(out),
            Scoped::Done(Err(error)) => Err(Early::Failed(error)),
            Scoped::Cancelled => Err(Early::Ended),
            Scoped::DeadlineExceeded => Err(Early::Failed(format!("{what} timed out"))),
        }
    }

    /// One account: a fresh reading, and where a window that applies is not running, one request and the reading
    /// after it. `sent` holds the pool accounts this pass sent a request: none is sent a second.
    async fn start(&self, host: &dyn StartHost, target: &StartTarget, sent: &mut HashSet<(String, String)>) -> Result<Started, Early> {
        let windows = self.bounded("usage reading", host.windows(target)).await?;
        let now = self.clock.now_ms();
        if running(&windows, now) {
            return Ok(Started { outcome: "running", next: next_reset(&windows, now) });
        }
        // The reading took its time: the switch turned off in it sends nothing.
        if self.closed() || !self.switched_on() {
            return Err(Early::Ended);
        }
        if !sent.insert((target.pool.clone(), target.account.clone())) {
            return Ok(Started { outcome: "shared", next: next_reset(&windows, now) });
        }
        self.bounded("request", host.ping(target)).await?;
        if Scope::new().cancel(&self.cancel).run(self.clock.sleep(QUOTA_START_SETTLE_MS as u64)).await == Scoped::Cancelled {
            return Err(Early::Ended);
        }
        match self.bounded("usage reading", host.windows(target)).await {
            Ok(windows) => Ok(Started { outcome: "pinged", next: next_reset(&windows, self.clock.now_ms()) }),
            Err(Early::Failed(error)) => Err(Early::Failed(format!("request sent, then {error}"))),
            Err(Early::Ended) => Err(Early::Ended),
        }
    }

    /// The switch as it is now. Off, nothing is sent and no reset stays held.
    fn switched_on(&self) -> bool {
        let on = (self.enabled)();
        self.on.store(on, Ordering::SeqCst);
        if !on {
            let dropped = {
                let mut held = self.held();
                let any = !held.is_empty();
                held.clear();
                any
            };
            if dropped {
                (self.log)("quota start off: held resets dropped");
            }
        }
        on
    }

    /// Runs the pass `trigger` asks for. A call that finds a pass in flight waits for that pass; after `stop` it does
    /// nothing.
    async fn tick(&self, trigger: Trigger) {
        if self.closed() {
            return;
        }
        let Ok(_pass) = self.in_flight.try_lock() else {
            let _ = Scope::new().cancel(&self.cancel).run(self.in_flight.lock()).await;
            return;
        };
        self.run_pass(trigger).await;
    }

    /// Looks at every account that holds nothing still ahead; a pass the timer starts for retries alone looks only at
    /// what is retried. Such a pass grants no retry of its own, so a failure never keeps the timer coming back; a reset
    /// that passes while it runs stays held for the pass the timer starts next.
    async fn run_pass(&self, trigger: Trigger) {
        if !self.switched_on() {
            return;
        }
        let retries = trigger == Trigger::Timer && {
            let now = self.clock.now_ms();
            !self.held().values().any(|held| !held.retry && held.due <= now)
        };
        let mut sent = HashSet::new();
        for (index, host) in self.hosts.iter().enumerate() {
            let list = Key::List(index);
            // Of a pass of retries: every account where the list is still owed (its accounts' passed resets wait for it),
            // else the accounts whose retry is due.
            let every = if retries {
                let now = self.clock.now_ms();
                let holds = self.held();
                if !holds.iter().any(|(key, held)| key.host() == index && held.retry && held.due <= now) {
                    continue;
                }
                holds.contains_key(&list)
            } else {
                true
            };
            let targets = match self.bounded("the account list", host.targets()).await {
                Ok(targets) => targets,
                Err(Early::Ended) => return,
                Err(Early::Failed(error)) => {
                    // Nothing is known of its accounts now: one whose reset has passed waits for the list, not for a timer of its own.
                    let now = self.clock.now_ms();
                    self.held().retain(|key, held| key.host() != index || *key == list || held.due > now || (retries && !held.retry));
                    self.failed(list, !retries, &format!("host={index} account list"), &error);
                    continue;
                }
            };
            self.held().retain(|key, _| match key {
                Key::List(of) => *of != index,
                Key::Account(of, target) => *of != index || targets.contains(target),
            });
            for target in targets {
                // Read again at every account: the switch turned off in the middle of a pass sends nothing further.
                if self.closed() || !self.switched_on() {
                    return;
                }
                let key = Key::Account(index, target.clone());
                // What it holds is still ahead (its windows run until that reset, or its retry is not due): nothing to look
                // at before then. A reset is not a pass of retries' to look at.
                let due = self.held().get(&key).map(|held| held.due <= self.clock.now_ms() && (held.retry || !retries));
                if !due.unwrap_or(every) {
                    continue;
                }
                let (provider, account) = (&target.provider, &target.account);
                match self.start(host.as_ref(), &target, &mut sent).await {
                    Ok(started) => {
                        let next = started.next.map_or_else(|| "none".to_owned(), |reset| format!("{reset:.0}"));
                        match started.next {
                            Some(reset) => self.held().insert(key, Held { due: reset + QUOTA_START_SETTLE_MS, retry: false }),
                            None => self.held().remove(&key),
                        };
                        let (model, outcome) = (&target.model, started.outcome);
                        (self.log)(&format!("quota start provider={provider} account={account} model={model} outcome={outcome} next={next}"));
                    }
                    Err(Early::Ended) => return,
                    Err(Early::Failed(error)) => self.failed(key, !retries, &format!("provider={provider} account={account}"), &error),
                }
            }
        }
    }

    /// The timer: a pass when the clock starts, when the switch turns, and when the earliest time held has passed.
    async fn run(self: Arc<Self>, mut changes: watch::Receiver<u64>) {
        let mut due = Some(Trigger::Evaluation);
        let mut watching = true;
        loop {
            // The pass runs under the token too: `stop` reaches it between host calls.
            if let Some(trigger) = due
                && Scope::new().cancel(&self.cancel).run(self.tick(trigger)).await == Scoped::Cancelled
            {
                return;
            }
            let wait = self.arm();
            let timer = async {
                match wait {
                    Some(ms) => self.clock.sleep(ms).await,
                    None => std::future::pending().await,
                }
            };
            let changed = async { if watching { changes.changed().await.is_ok() } else { std::future::pending().await } };
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => return,
                open = changed => {
                    watching = open;
                    // Every config write lands here; only the switch turning is a pass.
                    due = (open && (self.enabled)() != self.on.load(Ordering::SeqCst)).then_some(Trigger::Evaluation);
                }
                () = timer => due = Some(Trigger::Timer),
            }
        }
    }
}

pub struct QuotaStartScheduler {
    pass: Arc<Pass>,
    /// Ticks whenever the config changes: the switch is read then.
    changes: watch::Receiver<u64>,
    /// The timer's task, once started.
    started: Mutex<Option<JoinHandle<()>>>,
}

impl QuotaStartScheduler {
    /// `enabled` is the `quotaAutoStart` switch, read at every pass and before every account; `changes` ticks when the
    /// config it is read from changes.
    pub fn new(
        hosts: Vec<Arc<dyn StartHost>>,
        clock: Arc<dyn ResumeClock>,
        enabled: Arc<dyn Fn() -> bool + Send + Sync>,
        changes: watch::Receiver<u64>,
        log: ResumeLog,
    ) -> Self {
        let pass = Pass {
            hosts,
            clock,
            enabled,
            log,
            cancel: CancellationToken::new(),
            held: Mutex::default(),
            on: AtomicBool::new(false),
            in_flight: tokio::sync::Mutex::new(()),
        };
        Self { pass: Arc::new(pass), changes, started: Mutex::new(None) }
    }

    /// The delay the one timer would wait now, or none when no account holds a reset.
    pub fn armed_ms(&self) -> Option<u64> {
        self.pass.arm()
    }

    /// Runs a pass now (waiting for the one already running, if any), and answers the delay the timer re-arms for.
    /// After `stop` it runs nothing and answers none.
    pub async fn tick(&self) -> Option<u64> {
        if self.pass.closed() {
            return None;
        }
        self.pass.tick(Trigger::Evaluation).await;
        self.pass.arm()
    }

    /// Starts the clock with a pass of its own. A stopped clock stays stopped.
    pub fn start(&self) {
        let mut started = self.started.lock().unwrap_or_else(PoisonError::into_inner);
        if started.is_some() || self.pass.closed() {
            return;
        }
        let (pass, changes) = (self.pass.clone(), self.changes.clone());
        *started = Some(tokio::spawn(pass.run(changes)));
    }

    /// Ends the clock for good: the timer's task and the pass in flight (its call into the host is dropped, no further
    /// one starts) are over when this returns, and no tick runs after it.
    pub async fn stop(&self) {
        self.pass.cancel.cancel();
        let task = self.started.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(task) = task
            && let Err(error) = task.await
            && error.is_panic()
        {
            std::panic::resume_unwind(error.into_panic());
        }
        drop(self.pass.in_flight.lock().await);
    }
}
