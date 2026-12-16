//! The quota-start scheduler: which accounts a pass sends a request, what it holds for each, when its one timer is armed, and how
//! the switch, a failing account and a stop leave it. The clock is one the test moves.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::watch;

use super::quota_resume_scheduler::ResumeLog;
use super::quota_resume_scheduler_rules_tests::ManualClock;
use super::quota_start_scheduler::{QUOTA_START_RETRY_MS, QUOTA_START_SETTLE_MS, QuotaStartScheduler, StartHost, StartTarget, StartWindow};

const NOW: f64 = 1_800_000_000_000.0;
const SETTLE: u64 = QUOTA_START_SETTLE_MS as u64;
const RETRY: u64 = QUOTA_START_RETRY_MS as u64;
const HOUR: u64 = 3_600_000;
const DAY: u64 = 24 * HOUR;

/// A window `used` percent used whose reset is `reset_in` after the test's start; none: it names no reset.
fn window(used: f64, reset_in: Option<u64>) -> StartWindow {
    StartWindow { used_pct: Some(used), reset_at: reset_in.map(|ms| NOW + ms as f64) }
}

#[derive(Clone)]
enum Reading {
    Windows(Vec<StartWindow>),
    Fails(&'static str),
    /// The reading fails, this long after it was asked for.
    FailsLater(u64, &'static str),
    Hangs,
    /// The reading answers these windows, and the switch is off by the time it does.
    TurnsOff(Vec<StartWindow>),
}

#[derive(Clone, Copy, PartialEq)]
enum Ping {
    Refused,
    Hangs,
    /// The request is served, and the switch is off by the time it is.
    TurnsOff,
}

/// The accounts of one provider `p` and its pool `p`, each on the host's model.
struct Host {
    listing: Mutex<Result<Vec<&'static str>, &'static str>>,
    /// The model the provider's route names: `m` until a test changes it.
    model: Mutex<&'static str>,
    /// What each account's readings answer, in order; the last one again once they are used up.
    readings: Mutex<HashMap<&'static str, VecDeque<Reading>>>,
    /// The accounts whose request does not simply answer.
    pings: Mutex<HashMap<&'static str, Ping>>,
    /// Every reading and request, in order: `read <account>`, `ping <account>`.
    calls: Mutex<Vec<String>>,
    listed: AtomicUsize,
    on: Arc<AtomicBool>,
    clock: Arc<ManualClock>,
}

impl Host {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn call(&self, what: &str, target: &StartTarget) {
        assert_eq!((target.provider.as_str(), target.model.as_str()), ("p", *self.model.lock().unwrap()));
        self.calls.lock().unwrap().push(format!("{what} {}", target.account));
        self.clock.changed.notify_waiters();
    }
}

#[async_trait]
impl StartHost for Host {
    async fn targets(&self) -> Result<Vec<StartTarget>, String> {
        self.listed.fetch_add(1, Ordering::SeqCst);
        let listing = self.listing.lock().unwrap().clone().map_err(str::to_owned)?;
        let model = *self.model.lock().unwrap();
        Ok(listing.into_iter().map(|account| StartTarget { provider: "p".into(), account: account.into(), model: model.into(), pool: "p".into() }).collect())
    }

    async fn windows(&self, target: &StartTarget) -> Result<Vec<StartWindow>, String> {
        self.call("read", target);
        let reading = {
            let mut readings = self.readings.lock().unwrap();
            let of = readings.get_mut(target.account.as_str()).expect("a scripted account");
            if of.len() > 1 { of.pop_front().unwrap() } else { of[0].clone() }
        };
        match reading {
            Reading::Windows(windows) => Ok(windows),
            Reading::Fails(why) => Err(why.to_owned()),
            Reading::FailsLater(ms, why) => {
                self.clock.advance(ms as f64);
                Err(why.to_owned())
            }
            Reading::Hangs => std::future::pending().await,
            Reading::TurnsOff(windows) => {
                self.on.store(false, Ordering::SeqCst);
                Ok(windows)
            }
        }
    }

    async fn ping(&self, target: &StartTarget) -> Result<(), String> {
        self.call("ping", target);
        let ping = self.pings.lock().unwrap().get(target.account.as_str()).copied();
        match ping {
            None => Ok(()),
            Some(Ping::Refused) => Err("refused".to_owned()),
            Some(Ping::Hangs) => std::future::pending().await,
            Some(Ping::TurnsOff) => {
                self.on.store(false, Ordering::SeqCst);
                Ok(())
            }
        }
    }
}

struct Rig {
    scheduler: Arc<QuotaStartScheduler>,
    clock: Arc<ManualClock>,
    hosts: Vec<Arc<Host>>,
    on: Arc<AtomicBool>,
    /// How many times the switch was read.
    reads: Arc<AtomicUsize>,
    config: watch::Sender<u64>,
    log: Arc<Mutex<Vec<String>>>,
}

impl Rig {
    fn host(&self) -> &Host {
        &self.hosts[0]
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn logged(&self, line: &str) -> bool {
        self.log.lock().unwrap().iter().any(|logged| logged == line)
    }

    /// The config changed: the switch is `on` from here.
    fn switch(&self, on: bool) {
        self.on.store(on, Ordering::SeqCst);
        self.config.send_modify(|version| *version += 1);
    }
}

type Script = Vec<(&'static str, Vec<Reading>)>;

/// One host over `accounts`, the switch `on`.
fn rig(on: bool, accounts: Script) -> Rig {
    rig_over(on, vec![Ok(accounts)])
}

/// One host per entry: its scripted accounts, or why it cannot list them.
fn rig_over(on: bool, hosts: Vec<Result<Script, &'static str>>) -> Rig {
    let clock = Arc::new(ManualClock::new(NOW));
    let on = Arc::new(AtomicBool::new(on));
    let hosts: Vec<Arc<Host>> = hosts
        .into_iter()
        .map(|accounts| {
            let listing = accounts.as_ref().map(|accounts| accounts.iter().map(|(account, _)| *account).collect()).map_err(|why| *why);
            let readings = accounts.unwrap_or_default().into_iter().map(|(account, readings)| (account, VecDeque::from(readings))).collect();
            Arc::new(Host {
                listing: Mutex::new(listing),
                model: Mutex::new("m"),
                readings: Mutex::new(readings),
                pings: Mutex::default(),
                calls: Mutex::default(),
                listed: AtomicUsize::new(0),
                on: on.clone(),
                clock: clock.clone(),
            })
        })
        .collect();
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let line_log: ResumeLog = {
        let (sink, changed) = (log.clone(), clock.changed.clone());
        Arc::new(move |line: &str| {
            sink.lock().unwrap().push(line.to_owned());
            changed.notify_waiters();
        })
    };
    let reads = Arc::new(AtomicUsize::new(0));
    let enabled = {
        let (on, reads, changed) = (on.clone(), reads.clone(), clock.changed.clone());
        Arc::new(move || {
            reads.fetch_add(1, Ordering::SeqCst);
            changed.notify_waiters();
            on.load(Ordering::SeqCst)
        })
    };
    let (config, changes) = watch::channel(0);
    let scheduler =
        Arc::new(QuotaStartScheduler::new(hosts.iter().map(|host| host.clone() as Arc<dyn StartHost>).collect(), clock.clone(), enabled, changes, line_log));
    Rig { scheduler, clock, hosts, on, reads, config, log }
}

/// Waits until `done` holds, moving the clock through each wait for a provider to settle on the way.
async fn settling<T>(rig: &Rig, mut done: impl FnMut() -> Option<T> + Send) -> T {
    let mut moved = rig.clock.begun();
    loop {
        let seen = crate::eventually_on!(&[&rig.clock.changed], || match done() {
            Some(out) => Some(Some(out)),
            None => (rig.clock.begun() > moved && rig.clock.armed() == Some(SETTLE)).then_some(None),
        })
        .await;
        match seen {
            Some(out) => return out,
            None => {
                moved = rig.clock.begun();
                rig.clock.advance(SETTLE as f64);
            }
        }
    }
}

/// Runs one pass to its end; answers the delay the timer re-arms for.
async fn pass(rig: &Rig) -> Option<u64> {
    let ended: Arc<Mutex<Option<Option<u64>>>> = Arc::default();
    let task = tokio::spawn({
        let (scheduler, ended, changed) = (rig.scheduler.clone(), ended.clone(), rig.clock.changed.clone());
        async move {
            let armed = scheduler.tick().await;
            *ended.lock().unwrap() = Some(armed);
            changed.notify_waiters();
        }
    });
    let armed = settling(rig, || *ended.lock().unwrap()).await;
    task.await.unwrap();
    armed
}

fn pinged(account: &str, next_in: Option<u64>) -> String {
    outcome(account, "pinged", next_in)
}

fn outcome(account: &str, outcome: &str, next_in: Option<u64>) -> String {
    let next = next_in.map_or_else(|| "none".to_owned(), |ms| format!("{:.0}", NOW + ms as f64));
    format!("quota start provider=p account={account} model=m outcome={outcome} next={next}")
}

/// The line of `what` failing with `why`; `retry_in` after the test's start it is looked at once more, none: it is not.
fn failed(what: &str, retry_in: Option<u64>, why: &str) -> String {
    let retry = retry_in.map_or_else(|| "none".to_owned(), |ms| format!("{:.0}", NOW + ms as f64));
    format!("quota start failed {what} retry={retry}: {why}")
}

#[tokio::test]
async fn off_reads_and_sends_nothing() {
    let rig = rig(false, vec![("a", vec![Reading::Windows(vec![window(0.0, None)])])]);
    assert_eq!(pass(&rig).await, None);
    assert!(rig.host().calls().is_empty());
    assert_eq!(rig.host().listed.load(Ordering::SeqCst), 0, "the accounts are not even listed");
    assert!(rig.log().is_empty());
}

/// Anthropic's shape: an idle five-hour window names nothing used and no reset, beside a weekly one that runs.
#[tokio::test]
async fn an_idle_window_is_started_with_one_request_and_its_reset_held() {
    let week = window(40.0, Some(3 * DAY));
    let rig = rig(true, vec![("a", vec![Reading::Windows(vec![window(0.0, None), week]), Reading::Windows(vec![window(0.0, Some(5 * HOUR)), week])])]);
    let armed = pass(&rig).await;
    assert_eq!(rig.host().calls(), ["read a", "ping a", "read a"]);
    assert_eq!(rig.log(), [pinged("a", Some(5 * HOUR))]);
    // The reading after the request was taken a settle later; the timer waits for the reset and the settle after it.
    assert_eq!(armed, Some(5 * HOUR));
}

/// Codex's shape: an idle window names nothing used and a reset a whole window ahead of whenever it is read.
#[tokio::test]
async fn an_unused_window_whose_reset_slides_is_started() {
    let rig = rig(true, vec![("a", vec![Reading::Windows(vec![window(0.0, Some(5 * HOUR))]), Reading::Windows(vec![window(1.0, Some(5 * HOUR))])])]);
    pass(&rig).await;
    assert_eq!(rig.host().calls(), ["read a", "ping a", "read a"]);
    assert_eq!(rig.log(), [pinged("a", Some(5 * HOUR))]);
}

#[tokio::test]
async fn windows_in_use_are_sent_nothing_and_their_earliest_reset_is_held() {
    let rig = rig(true, vec![("a", vec![Reading::Windows(vec![window(12.0, Some(2 * HOUR)), window(100.0, Some(3 * DAY))])])]);
    assert_eq!(pass(&rig).await, Some(2 * HOUR + SETTLE));
    assert_eq!(rig.host().calls(), ["read a"]);
    assert_eq!(rig.log(), [outcome("a", "running", Some(2 * HOUR))]);
}

/// An account none of whose windows applies to its model has nothing to start.
#[tokio::test]
async fn an_account_with_no_window_of_its_model_is_sent_nothing() {
    let rig = rig(true, vec![("a", vec![Reading::Windows(Vec::new())])]);
    assert_eq!(pass(&rig).await, None);
    assert_eq!(rig.host().calls(), ["read a"]);
}

#[tokio::test]
async fn a_held_reset_that_passes_starts_the_next_window_and_the_timer_is_armed_for_its_reset() {
    let rig = rig(
        true,
        vec![(
            "a",
            vec![
                Reading::Windows(vec![window(30.0, Some(HOUR))]),
                // Read a settle past the reset: the window that ended still shows, its reset behind.
                Reading::Windows(vec![window(30.0, Some(HOUR))]),
                Reading::Windows(vec![window(1.0, Some(6 * HOUR))]),
            ],
        )],
    );
    rig.scheduler.start();
    settling(&rig, || (rig.clock.armed() == Some(HOUR + SETTLE)).then_some(())).await;
    assert_eq!(rig.host().calls(), ["read a"], "the start's own pass finds the window in use");

    rig.clock.advance((HOUR + SETTLE) as f64);
    // The request went out at the reset and a settle; the reading after it one settle later.
    settling(&rig, || (rig.clock.armed() == Some(5 * HOUR - SETTLE)).then_some(())).await;
    assert_eq!(rig.host().calls(), ["read a", "read a", "ping a", "read a"]);
    assert_eq!(rig.log(), [outcome("a", "running", Some(HOUR)), pinged("a", Some(6 * HOUR))]);
    rig.scheduler.stop().await;
}

/// A request after which the reading still names no reset ahead: no timer is armed for the account, so nothing sends it
/// another by itself. The next pass tries once more.
#[tokio::test]
async fn a_request_that_brings_no_reset_is_not_repeated_until_another_pass() {
    let rig = rig(true, vec![("a", vec![Reading::Windows(vec![window(0.0, None)])])]);
    rig.scheduler.start();
    settling(&rig, || rig.logged(&pinged("a", None)).then_some(())).await;
    assert_eq!(rig.host().calls(), ["read a", "ping a", "read a"]);
    assert_eq!((rig.scheduler.armed_ms(), rig.clock.armed()), (None, None), "no reset is held and no timer set");
    rig.clock.advance((30 * DAY) as f64);
    assert_eq!(rig.clock.armed(), None);

    assert_eq!(pass(&rig).await, None);
    assert_eq!(rig.host().calls(), ["read a", "ping a", "read a", "read a", "ping a", "read a"]);
    rig.scheduler.stop().await;
}

#[tokio::test]
async fn the_switch_turned_off_drops_the_timer_and_turned_on_runs_a_pass() {
    let rig = rig(true, vec![("a", vec![Reading::Windows(vec![window(30.0, Some(HOUR))]), Reading::Windows(vec![window(30.0, Some(5 * HOUR))])])]);
    rig.scheduler.start();
    settling(&rig, || (rig.clock.armed() == Some(HOUR + SETTLE)).then_some(())).await;

    // A change of the config that leaves the switch as it was is no pass.
    let reads = rig.reads.load(Ordering::SeqCst);
    rig.switch(true);
    crate::eventually_on!(&[&rig.clock.changed], || (rig.reads.load(Ordering::SeqCst) > reads).then_some(())).await;

    rig.switch(false);
    crate::eventually_on!(&[&rig.clock.changed], || rig.logged("quota start off: held resets dropped").then_some(())).await;
    assert_eq!(rig.host().listed.load(Ordering::SeqCst), 1, "only the start's pass listed the accounts");
    assert_eq!((rig.scheduler.armed_ms(), rig.clock.armed()), (None, None));
    rig.clock.advance((2 * HOUR) as f64);
    assert_eq!(rig.clock.armed(), None, "the reset that passed fires nothing");
    assert_eq!(rig.host().calls(), ["read a"]);

    rig.switch(true);
    settling(&rig, || (rig.clock.armed() == Some(3 * HOUR + SETTLE)).then_some(())).await;
    assert_eq!(rig.host().calls(), ["read a", "read a"]);
    rig.scheduler.stop().await;
}

/// The switch is read before every account: turned off while a pass runs, the accounts after it are sent nothing.
#[tokio::test]
async fn the_switch_turned_off_during_a_pass_ends_it() {
    let idle = || vec![Reading::Windows(vec![window(0.0, None)]), Reading::Windows(vec![window(1.0, Some(5 * HOUR))])];
    let rig = rig(true, vec![("a", idle()), ("b", idle())]);
    rig.host().pings.lock().unwrap().insert("a", Ping::TurnsOff);
    assert_eq!(pass(&rig).await, None);
    assert_eq!(rig.host().calls(), ["read a", "ping a", "read a"]);
    assert_eq!(rig.log(), [pinged("a", Some(5 * HOUR)), "quota start off: held resets dropped".to_owned()]);
}

/// The switch is read again once the reading is in: turned off while the reading was taken, the idle window it found
/// is sent nothing.
#[tokio::test]
async fn the_switch_turned_off_while_an_account_is_read_sends_it_nothing() {
    let idle = vec![window(0.0, None)];
    let rig = rig(true, vec![("a", vec![Reading::TurnsOff(idle.clone())]), ("b", vec![Reading::Windows(idle)])]);
    assert_eq!(pass(&rig).await, None);
    assert_eq!(rig.host().calls(), ["read a"]);
}

/// A provider's roster and the agent started from it list one account of one pool: the pass sends that account one
/// request, and the second host's own windows are still read.
#[tokio::test]
async fn a_pool_account_two_hosts_list_is_sent_one_request_in_a_pass() {
    let idle = || vec![Reading::Windows(vec![window(0.0, None)])];
    let rig = rig_over(true, vec![Ok(vec![("a", idle())]), Ok(vec![("a", idle()), ("b", idle())])]);
    assert_eq!(pass(&rig).await, None);
    assert_eq!(rig.hosts[0].calls(), ["read a", "ping a", "read a"]);
    assert_eq!(rig.hosts[1].calls(), ["read a", "read b", "ping b", "read b"]);
    assert_eq!(rig.log(), [pinged("a", None), outcome("a", "shared", None), pinged("b", None)]);
}

/// A reset is held for the account on the model it was read for: once the provider's route names another model, the
/// account is read again though the reset held for the model before is still ahead, and that hold is gone.
#[tokio::test]
async fn a_reset_held_for_one_model_does_not_keep_the_account_from_being_read_for_another() {
    let rig = rig(true, vec![("a", vec![Reading::Windows(vec![window(30.0, Some(HOUR))]), Reading::Windows(vec![window(30.0, Some(3 * HOUR))])])]);
    assert_eq!(pass(&rig).await, Some(HOUR + SETTLE));
    *rig.host().model.lock().unwrap() = "n";
    assert_eq!(pass(&rig).await, Some(3 * HOUR + SETTLE), "only the new model's reset is held");
    assert_eq!(rig.host().calls(), ["read a", "read a"]);
    assert_eq!(rig.log()[1], outcome("a", "running", Some(3 * HOUR)).replace("model=m", "model=n"));
}

#[tokio::test]
async fn an_account_that_fails_does_not_keep_the_others_from_starting() {
    let idle = Reading::Windows(vec![window(0.0, None)]);
    let rig = rig(
        true,
        vec![
            ("a", vec![Reading::Fails("usage endpoint answered 500")]),
            ("b", vec![idle.clone()]),
            ("c", vec![idle.clone(), Reading::Fails("usage endpoint answered 500")]),
            ("d", vec![idle, Reading::Windows(vec![window(1.0, Some(5 * HOUR))])]),
        ],
    );
    rig.host().pings.lock().unwrap().insert("b", Ping::Refused);
    let armed = pass(&rig).await;
    assert_eq!(rig.host().calls(), ["read a", "read b", "ping b", "read c", "ping c", "read c", "read d", "ping d", "read d"]);
    assert_eq!(
        rig.log(),
        [
            failed("provider=p account=a", Some(RETRY), "usage endpoint answered 500"),
            failed("provider=p account=b", Some(RETRY), "refused"),
            // Its request was settled after before the reading failed.
            failed("provider=p account=c", Some(SETTLE + RETRY), "request sent, then usage endpoint answered 500"),
            pinged("d", Some(5 * HOUR)),
        ]
    );
    // Two requests were settled after: c's and d's. The timer waits for the first retry, not for d's reset.
    assert_eq!(armed, Some(RETRY - 2 * SETTLE));
}

/// A reset that passes while nothing can be read (the machine awake before its network) is not lost: the account is
/// looked at once more a retry later. One that fails again holds nothing, so no timer keeps asking.
#[tokio::test]
async fn a_failed_account_is_looked_at_once_more_and_then_holds_nothing() {
    let rig = rig(
        true,
        vec![
            ("a", vec![Reading::Fails("offline")]),
            ("b", vec![Reading::Fails("offline"), Reading::Windows(vec![window(30.0, Some(HOUR))])]),
            ("c", vec![Reading::Windows(vec![window(0.0, None)])]),
        ],
    );
    rig.host().pings.lock().unwrap().insert("c", Ping::Refused);
    rig.scheduler.start();
    settling(&rig, || (rig.clock.armed() == Some(RETRY)).then_some(())).await;
    assert_eq!(rig.host().calls(), ["read a", "read b", "read c", "ping c"]);

    rig.clock.advance(RETRY as f64);
    settling(&rig, || (rig.clock.armed() == Some(HOUR + SETTLE - RETRY)).then_some(())).await;
    assert_eq!(rig.host().calls(), ["read a", "read b", "read c", "ping c", "read a", "read b", "read c", "ping c"]);
    assert_eq!(
        rig.log()[3..],
        [failed("provider=p account=a", None, "offline"), outcome("b", "running", Some(HOUR)), failed("provider=p account=c", None, "refused")]
    );
    rig.scheduler.stop().await;
}

/// Two accounts that keep failing, the second a minute after the first: the timer that comes for one's retry does not
/// look at the other, whose retry is spent, as an account never looked at. Each is read twice and the timer is left
/// unarmed.
#[tokio::test]
async fn accounts_that_fail_at_different_times_are_each_retried_once_and_then_left() {
    const MINUTE: u64 = 60_000;
    let rig = rig(true, vec![("a", vec![Reading::Fails("offline")]), ("b", vec![Reading::FailsLater(MINUTE, "offline")])]);
    rig.scheduler.start();
    settling(&rig, || (rig.clock.armed() == Some(RETRY - MINUTE)).then_some(())).await;
    assert_eq!(rig.host().calls(), ["read a", "read b"]);

    rig.clock.advance((RETRY - MINUTE) as f64);
    settling(&rig, || (rig.clock.armed() == Some(MINUTE)).then_some(())).await;
    assert_eq!(rig.host().calls(), ["read a", "read b", "read a"], "b's retry is still ahead");

    rig.clock.advance(MINUTE as f64);
    settling(&rig, || (rig.log().len() == 4).then_some(())).await;
    assert_eq!(rig.log()[2..], [failed("provider=p account=a", None, "offline"), failed("provider=p account=b", None, "offline")]);
    assert_eq!(rig.host().calls(), ["read a", "read b", "read a", "read b"]);
    assert_eq!((rig.scheduler.armed_ms(), rig.clock.armed()), (None, None), "nothing is held and no timer set");
    rig.scheduler.stop().await;
}

/// A reset that passes while the timer's pass for another account's retry runs is not that pass's to look at: the
/// timer comes back for it at once, and its reading that fails then is taken once more a retry later.
#[tokio::test]
async fn a_reset_that_passes_during_a_pass_of_retries_is_looked_at_next_and_keeps_its_retry() {
    const SECOND: u64 = 1_000;
    let rig = rig(
        true,
        vec![
            ("a", vec![Reading::Fails("offline"), Reading::FailsLater(10 * SECOND, "offline"), Reading::Fails("offline")]),
            ("b", vec![Reading::Windows(vec![window(30.0, Some(RETRY + SECOND))]), Reading::Fails("offline"), Reading::Windows(vec![window(30.0, Some(DAY))])]),
        ],
    );
    rig.scheduler.start();
    settling(&rig, || (rig.clock.armed() == Some(RETRY)).then_some(())).await;
    assert_eq!(rig.host().calls(), ["read a", "read b"]);

    // a's retry takes ten seconds to fail, and b's reset passes in them.
    rig.clock.advance(RETRY as f64);
    settling(&rig, || (rig.clock.armed() == Some(0)).then_some(())).await;
    assert_eq!(rig.host().calls(), ["read a", "read b", "read a"], "b's reset is left to the timer, set for now");

    rig.clock.advance(0.0);
    settling(&rig, || (rig.log().len() == 5).then_some(())).await;
    let then = RETRY + 10 * SECOND;
    assert_eq!(rig.log()[3..], [failed("provider=p account=a", Some(then + RETRY), "offline"), failed("provider=p account=b", Some(then + RETRY), "offline")]);

    settling(&rig, || (rig.clock.armed() == Some(RETRY)).then_some(())).await;
    rig.clock.advance(RETRY as f64);
    settling(&rig, || (rig.log().len() == 7).then_some(())).await;
    assert_eq!(rig.log()[5..], [failed("provider=p account=a", None, "offline"), outcome("b", "running", Some(DAY))]);
    assert_eq!(rig.host().calls(), ["read a", "read b", "read a", "read a", "read b", "read a", "read b"]);
    rig.scheduler.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_hung_reading_fails_its_account_and_the_pass_goes_on() {
    let rig = rig(true, vec![("a", vec![Reading::Hangs]), ("b", vec![Reading::Windows(vec![window(30.0, Some(HOUR))])])]);
    // Nothing moves but the paused tokio clock, which jumps to the host-call bound while a's reading hangs.
    let armed = rig.scheduler.tick().await;
    assert_eq!(rig.host().calls(), ["read a", "read b"]);
    assert_eq!(rig.log(), [failed("provider=p account=a", Some(RETRY), "usage reading timed out"), outcome("b", "running", Some(HOUR))]);
    assert_eq!(armed, Some(RETRY));
}

/// The provider whose accounts cannot be listed is logged; the other provider's accounts are started all the same.
#[tokio::test]
async fn a_host_that_cannot_list_its_accounts_does_not_keep_the_next_from_starting() {
    let rig = rig_over(true, vec![Err("the roster could not be read"), Ok(vec![("a", vec![Reading::Windows(vec![window(30.0, Some(HOUR))])])])]);
    assert_eq!(pass(&rig).await, Some(RETRY));
    assert_eq!(rig.hosts[1].calls(), ["read a"]);
    assert_eq!(rig.log(), [failed("host=0 account list", Some(RETRY), "the roster could not be read"), outcome("a", "running", Some(HOUR))]);
}

/// The accounts cannot be listed when a held reset passes: the list is asked for once more a retry later and then left,
/// and the reset that passed does not keep the timer firing.
#[tokio::test]
async fn an_account_list_that_fails_when_a_reset_passes_is_asked_for_once_more_and_then_left() {
    let rig = rig(true, vec![("a", vec![Reading::Windows(vec![window(30.0, Some(HOUR))])])]);
    rig.scheduler.start();
    settling(&rig, || (rig.clock.armed() == Some(HOUR + SETTLE)).then_some(())).await;
    *rig.host().listing.lock().unwrap() = Err("the roster could not be read");

    rig.clock.advance((HOUR + SETTLE) as f64);
    settling(&rig, || (rig.clock.armed() == Some(RETRY)).then_some(())).await;
    rig.clock.advance(RETRY as f64);
    settling(&rig, || rig.logged(&failed("host=0 account list", None, "the roster could not be read")).then_some(())).await;

    assert_eq!((rig.scheduler.armed_ms(), rig.clock.armed()), (None, None), "nothing is held and no timer set");
    assert_eq!(rig.host().listed.load(Ordering::SeqCst), 3);
    assert_eq!(rig.host().calls(), ["read a"]);
    rig.scheduler.stop().await;
}

/// The list fails when one account's reset passes, and answers again when another account's retry comes first: the
/// account whose reset passed is looked at then, not left until the next start.
#[tokio::test]
async fn an_account_whose_reset_passed_under_a_failed_list_is_looked_at_when_the_list_answers_for_anothers_retry() {
    const MINUTE: u64 = 60_000;
    let rig = rig(
        true,
        vec![
            ("a", vec![Reading::Fails("offline")]),
            ("b", vec![Reading::Windows(vec![window(30.0, Some(2 * MINUTE))]), Reading::Windows(vec![window(30.0, Some(DAY))])]),
        ],
    );
    rig.scheduler.start();
    settling(&rig, || (rig.clock.armed() == Some(2 * MINUTE + SETTLE)).then_some(())).await;
    let listing = rig.host().listing.lock().unwrap().clone();
    *rig.host().listing.lock().unwrap() = Err("the roster could not be read");

    rig.clock.advance((2 * MINUTE + SETTLE) as f64);
    settling(&rig, || (rig.clock.armed() == Some(RETRY - 2 * MINUTE - SETTLE)).then_some(())).await;
    *rig.host().listing.lock().unwrap() = listing;

    rig.clock.advance((RETRY - 2 * MINUTE - SETTLE) as f64);
    settling(&rig, || (rig.clock.armed() == Some(DAY + SETTLE - RETRY)).then_some(())).await;
    assert_eq!(rig.host().calls(), ["read a", "read b", "read a", "read b"]);
    rig.scheduler.stop().await;
}

/// A pass looks only at the accounts that hold no reset still ahead: the one whose windows run is not read again when
/// another's reset passes.
#[tokio::test]
async fn an_account_whose_reset_is_ahead_is_left_alone_when_anothers_passes() {
    let rig = rig(
        true,
        vec![
            ("a", vec![Reading::Windows(vec![window(30.0, Some(HOUR))]), Reading::Windows(vec![window(5.0, Some(6 * HOUR))])]),
            ("b", vec![Reading::Windows(vec![window(30.0, Some(3 * HOUR))])]),
        ],
    );
    assert_eq!(pass(&rig).await, Some(HOUR + SETTLE));
    assert_eq!(rig.host().calls(), ["read a", "read b"]);
    rig.clock.advance((HOUR + SETTLE) as f64);
    assert_eq!(pass(&rig).await, Some(2 * HOUR), "the timer goes on to the other account's reset");
    assert_eq!(rig.host().calls(), ["read a", "read b", "read a"]);
}

/// An account that is no longer listed (signed out, its route removed) holds nothing.
#[tokio::test]
async fn an_account_that_is_no_longer_listed_holds_no_reset() {
    let rig = rig(true, vec![("a", vec![Reading::Windows(vec![window(30.0, Some(HOUR))])])]);
    assert_eq!(pass(&rig).await, Some(HOUR + SETTLE));
    *rig.host().listing.lock().unwrap() = Ok(Vec::new());
    assert_eq!(pass(&rig).await, None);
    assert_eq!(rig.host().calls(), ["read a"]);
}

#[tokio::test]
async fn nothing_is_read_or_sent_after_stop() {
    let rig = rig(true, vec![("a", vec![Reading::Windows(vec![window(30.0, Some(HOUR))])])]);
    rig.scheduler.start();
    settling(&rig, || (rig.clock.armed() == Some(HOUR + SETTLE)).then_some(())).await;
    rig.scheduler.stop().await;
    assert_eq!(rig.clock.armed(), None, "the timer is gone once stop returns");
    rig.clock.advance((HOUR + SETTLE) as f64);
    assert_eq!(rig.scheduler.tick().await, None, "a tick after stop runs nothing");
    rig.scheduler.start();
    assert_eq!(rig.clock.armed(), None, "a stopped clock stays stopped");
    assert_eq!(rig.host().calls(), ["read a"]);
}

/// A request that never answers does not hold the stop.
#[tokio::test]
async fn stop_ends_a_request_in_flight_and_starts_no_further_account() {
    let idle = || vec![Reading::Windows(vec![window(0.0, None)])];
    let rig = rig(true, vec![("a", idle()), ("b", idle())]);
    rig.host().pings.lock().unwrap().insert("a", Ping::Hangs);
    rig.scheduler.start();
    crate::eventually_on!(&[&rig.clock.changed], || (rig.host().calls() == ["read a", "ping a"]).then_some(())).await;
    rig.scheduler.stop().await;
    assert_eq!(rig.host().calls(), ["read a", "ping a"]);
    assert_eq!(rig.scheduler.armed_ms(), None);
}
