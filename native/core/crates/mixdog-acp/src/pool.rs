//! The Google accounts a preset's CLI is started under, one per session, from one of Mixdog's account pools
//! ([`crate::preset::Quirks::account_pool`]). Each account has a home of its own under the preset's
//! (`<acp data>/homes/<preset id>/accounts/<digest>/`), where the CLI keeps its sign-in and its conversations: the
//! account's token is written there before each start, and the CLI is told to keep its sign-in in that file rather
//! than in the system's credential store, which holds one sign-in for every home.
//!
//! A thread keeps the account it started on while that account has quota; a spent account is passed over until its
//! window resets, and the next start of the thread goes round the pool from the account its id names.

use std::sync::Arc;
use std::time::UNIX_EPOCH;

use async_trait::async_trait;
use mixdog_core_api::domain::common::AbsPath;
use mixdog_core_api::ids::ThreadId;
use serde_json::json;

use crate::agents::Agents;
use crate::agents::lock;
use crate::preset::AgentPreset;
use crate::session::Program;

/// One account of a pool that holds a sign-in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolAccount {
    /// The pool's id of it (`default` or a UUID).
    pub id: String,
    pub email: String,
}

/// An account's sign-in as the CLI is handed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolToken {
    pub access_token: String,
    pub refresh_token: String,
    /// Epoch milliseconds.
    pub expires_at_ms: u64,
    pub email: String,
}

/// Mixdog's account pools, as a pooled preset reads them.
#[async_trait]
pub trait AccountPool: Send + Sync {
    /// The accounts of `pool` that hold a sign-in, in the pool's order.
    async fn accounts(&self, pool: &str) -> Vec<PoolAccount>;
    /// Account `id`'s sign-in, its access token refreshed where it expires soon. `Err` says why there is none.
    async fn token(&self, pool: &str, id: &str) -> Result<PoolToken, String>;
}

/// Where the CLI keeps its sign-in under a home: `<home>/.gemini/antigravity-cli/antigravity-oauth-token`.
pub(crate) const TOKEN_FILE: [&str; 3] = [".gemini", "antigravity-cli", "antigravity-oauth-token"];

/// What tells the CLI to keep its sign-in in [`TOKEN_FILE`]: with it set the CLI takes itself to run where no system
/// credential store can be reached.
const FILE_AUTH: (&str, &str) = ("SSH_TTY", "mixdog-agy-file-auth");

/// How long a spent account is passed over when the quota report names no reset.
pub(crate) const UNSCHEDULED_BLOCK_MS: i64 = 30 * 60_000;

/// The folder of `email`'s home among the preset's account homes.
pub(crate) fn home_name(email: &str) -> String {
    crate::session::digest(&format!("email:{}", email.trim().to_lowercase()))
}

/// The order a thread tries a pool of `count` accounts in: from the one its id names, round the pool.
pub(crate) fn order(thread: &str, count: usize) -> Vec<usize> {
    if count == 0 {
        return Vec::new();
    }
    let hash = u64::from_str_radix(&crate::session::digest(thread), 16).unwrap_or(0);
    let start = usize::try_from(hash % count as u64).unwrap_or(0);
    (0..count).map(|step| (start + step) % count).collect()
}

/// The variables a CLI started under `home` runs with: its user folder is the account's home, and its sign-in is kept
/// in a file there.
pub(crate) fn env(home: &str) -> Vec<(String, String)> {
    let mut env = vec![("HOME".to_owned(), home.to_owned()), (FILE_AUTH.0.to_owned(), FILE_AUTH.1.to_owned())];
    if cfg!(windows) {
        env.push(("USERPROFILE".to_owned(), home.to_owned()));
    }
    env
}

/// The text of [`TOKEN_FILE`] for `token`, as the CLI writes it after its own sign-in.
pub(crate) fn token_document(token: &PoolToken) -> String {
    json!({
        "token": {
            "access_token": token.access_token,
            "token_type": "Bearer",
            "refresh_token": token.refresh_token,
            "expiry": iso_time(token.expires_at_ms),
        },
        "auth_method": "consumer",
        "id_token_email": token.email,
    })
    .to_string()
}

/// `ms`, epoch milliseconds, as an RFC 3339 time in UTC.
fn iso_time(ms: u64) -> String {
    let (days, rest) = ((ms / 86_400_000) as i64, ms % 86_400_000);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's `civil_from_days`).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (hour, minute, second, milli) = (rest / 3_600_000, rest / 60_000 % 60, rest / 1_000 % 60, rest % 1_000);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{milli:03}Z")
}

fn now_ms() -> i64 {
    mixdog_rt::wall_clock!().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

impl Agents {
    /// Binds Mixdog's account pools: a preset that names one starts its CLI under its accounts from here on.
    pub fn bind_account_pool(&self, pool: Arc<dyn AccountPool>) {
        let _ = self.account_pool.set(pool);
    }

    /// The pool `preset`'s CLI is started from, with its name: `None` where the preset names none or none is bound.
    fn pool_of<'a>(&'a self, preset: &'a AgentPreset) -> Option<(&'a dyn AccountPool, &'a str)> {
        Some((self.account_pool.get()?.as_ref(), preset.quirks.account_pool.as_deref()?))
    }

    /// Whether `preset` starts its CLI from an account pool.
    pub(crate) fn pools(&self, preset: &AgentPreset) -> bool {
        self.pool_of(preset).is_some()
    }

    /// Whether account `id` spent its quota for `preset` and its window has not reset by `now`.
    fn spent(&self, preset: &AgentPreset, id: &str, now: i64) -> bool {
        lock(&self.spent_accounts).get(&(preset.id.clone(), id.to_owned())).is_some_and(|until| *until > now)
    }

    /// The home of `email`'s account among `preset`'s.
    fn account_home(&self, preset: &AgentPreset, email: &str) -> std::path::PathBuf {
        self.home(preset).join("accounts").join(home_name(email))
    }

    /// `program` started under one account of `preset`'s pool, its token written in the account's home first: the account
    /// `thread` runs on while it has quota, else the first of the pool's with quota left in the thread's order (`None`:
    /// in the pool's order), else, every account being spent, the first in that order. `program` as it is where the
    /// preset names no pool or its pool holds no account. `Err` says why no account of the pool could be started under.
    pub(crate) async fn pooled(&self, preset: &AgentPreset, program: Program, thread: Option<&ThreadId>) -> Result<Program, String> {
        let Some((pool, name)) = self.pool_of(preset) else { return Ok(program) };
        let accounts = pool.accounts(name).await;
        if accounts.is_empty() {
            return Ok(program);
        }
        let now = now_ms();
        let round = match thread {
            Some(thread) => order(thread.as_str(), accounts.len()),
            None => (0..accounts.len()).collect(),
        };
        let kept = thread.and_then(|thread| lock(&self.pooled_threads).get(thread).cloned());
        let (left, spent): (Vec<usize>, Vec<usize>) = round.into_iter().partition(|&at| !self.spent(preset, &accounts[at].id, now));
        let kept = kept.and_then(|kept| left.iter().copied().find(|&at| accounts[at].id == kept));
        let tried = kept.into_iter().chain(left.into_iter().filter(|&at| Some(at) != kept)).chain(spent);
        let mut why = Vec::new();
        for at in tried {
            let account = &accounts[at];
            let token = match pool.token(name, &account.id).await {
                Ok(token) => token,
                Err(error) => {
                    why.push(format!("{}: {error}", account.email));
                    continue;
                }
            };
            let home = self.account_home(preset, if token.email.is_empty() { &account.email } else { &token.email });
            let Some(file) = AbsPath::new(TOKEN_FILE.iter().fold(home.clone(), |path, part| path.join(part))) else {
                why.push(format!("{}: its home has no absolute place", account.email));
                continue;
            };
            if let Err(error) = self.parts.files.replace(file, token_document(&token)).await {
                why.push(format!("{}: its sign-in was not written: {error}", account.email));
                continue;
            }
            if let Some(thread) = thread {
                lock(&self.pooled_threads).insert(thread.clone(), account.id.clone());
            }
            let mut program = program;
            program.env.extend(env(&home.to_string_lossy()));
            return Ok(program);
        }
        Err(format!("no account of the {name} pool could be started under ({})", why.join("; ")))
    }

    /// The account `thread` runs `preset` on spent its quota: it is passed over until `reset_at` (epoch milliseconds; a
    /// while where the report names none). Whether another account of the pool has quota left, which the thread's next
    /// start goes on under.
    pub(crate) async fn account_spent(&self, preset: &AgentPreset, thread: &ThreadId, reset_at: Option<u64>) -> bool {
        let Some((pool, name)) = self.pool_of(preset) else { return false };
        let Some(id) = lock(&self.pooled_threads).get(thread).cloned() else { return false };
        let now = now_ms();
        let until = reset_at.and_then(|at| i64::try_from(at).ok()).filter(|at| *at > now).unwrap_or(now + UNSCHEDULED_BLOCK_MS);
        lock(&self.spent_accounts).insert((preset.id.clone(), id.clone()), until);
        let accounts = pool.accounts(name).await;
        let other = accounts.iter().any(|account| account.id != id && !self.spent(preset, &account.id, now));
        tracing::info!("[acp] {}'s account {id} of the {name} pool spent its quota until {until}; another has quota left: {other}", preset.id);
        other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_is_written_as_rfc_3339_in_utc() {
        assert_eq!(iso_time(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_time(1_796_367_419_605), "2026-12-04T06:56:59.605Z");
        assert_eq!(iso_time(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn a_thread_goes_round_the_whole_pool_from_the_account_its_id_names() {
        for thread in ["sess_a", "sess_b", "sess_c"] {
            let mut tried = order(thread, 3);
            assert_eq!(tried, order(thread, 3), "the order is the thread's own");
            tried.sort_unstable();
            assert_eq!(tried, [0, 1, 2]);
        }
        assert!(order("sess_a", 0).is_empty());
        let starts: std::collections::HashSet<usize> = (0..32).map(|n| order(&format!("sess_{n}"), 2)[0]).collect();
        assert_eq!(starts.len(), 2, "threads start on every account");
    }

    #[test]
    fn the_token_file_is_the_clis_own_form() {
        let token = PoolToken { access_token: "a".into(), refresh_token: "r".into(), expires_at_ms: 0, email: "x@y".into() };
        let doc: serde_json::Value = serde_json::from_str(&token_document(&token)).unwrap();
        assert_eq!(doc["auth_method"], "consumer");
        assert_eq!(doc["id_token_email"], "x@y");
        assert_eq!(doc["token"], json!({ "access_token": "a", "token_type": "Bearer", "refresh_token": "r", "expiry": "1970-01-01T00:00:00.000Z" }));
        assert_eq!(home_name("X@Y "), home_name("x@y"), "an address names one home whatever its case");
    }
}

#[cfg(test)]
mod rotation_tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use mixdog_core_api::domain::common::EventSource;
    use mixdog_core_api::domain::process::ProcessError;
    use mixdog_core_api::domain::process::ProcessEvent;
    use mixdog_core_api::domain::process::ProcessInfo;
    use mixdog_core_api::domain::process::ProcessManager;
    use mixdog_core_api::domain::process::PtySize;
    use mixdog_core_api::domain::process::SpawnRequest;
    use mixdog_core_api::domain::process::SpawnedProcess;
    use mixdog_protocol::ProcessHandle;

    use super::*;
    use crate::files::TextFiles;

    /// No process is started: choosing an account starts none.
    struct NoProcesses;

    #[async_trait]
    impl ProcessManager for NoProcesses {
        async fn spawn(&self, _: SpawnRequest) -> Result<SpawnedProcess, ProcessError> {
            Err(ProcessError::UnknownHandle)
        }
        fn subscribe(&self, _: &ProcessHandle, _: Option<u64>) -> Result<Box<dyn EventSource<ProcessEvent>>, ProcessError> {
            Err(ProcessError::UnknownHandle)
        }
        fn subscribe_holding(&self, _: &ProcessHandle, _: Option<u64>) -> Result<Box<dyn EventSource<ProcessEvent>>, ProcessError> {
            Err(ProcessError::UnknownHandle)
        }
        async fn write_stdin(&self, _: &ProcessHandle, _: Vec<u8>) -> Result<(), ProcessError> {
            Err(ProcessError::UnknownHandle)
        }
        fn close_stdin(&self, _: &ProcessHandle) -> Result<(), ProcessError> {
            Err(ProcessError::UnknownHandle)
        }
        fn resize_pty(&self, _: &ProcessHandle, _: PtySize) -> Result<(), ProcessError> {
            Err(ProcessError::UnknownHandle)
        }
        fn kill(&self, _: &ProcessHandle) -> Result<(), ProcessError> {
            Err(ProcessError::UnknownHandle)
        }
        fn list(&self) -> Vec<ProcessInfo> {
            Vec::new()
        }
    }

    /// What was written, by path.
    #[derive(Default)]
    struct Written(Mutex<HashMap<std::path::PathBuf, String>>);

    #[async_trait]
    impl TextFiles for Written {
        async fn read(&self, _: AbsPath) -> Result<String, String> {
            Err("not read here".into())
        }
        async fn resolved(&self, path: AbsPath) -> Result<AbsPath, String> {
            Ok(path)
        }
        async fn create(&self, _: AbsPath, _: String) -> Result<(), String> {
            Ok(())
        }
        async fn replace(&self, path: AbsPath, text: String) -> Result<(), String> {
            lock(&self.0).insert(path.as_path().to_path_buf(), text);
            Ok(())
        }
    }

    struct NoRefusals;

    #[async_trait]
    impl crate::agents::Refusals for NoRefusals {
        async fn read(&self) -> HashMap<String, String> {
            HashMap::new()
        }
        async fn keep(&self, _: HashMap<String, String>) {}
        async fn read_windows(&self) -> crate::agents::Windows {
            HashMap::new()
        }
        async fn keep_windows(&self, _: crate::agents::Windows) {}
    }

    /// Two signed-in accounts; `refused` names one whose sign-in cannot be refreshed.
    struct Two {
        refused: Option<&'static str>,
    }

    #[async_trait]
    impl AccountPool for Two {
        async fn accounts(&self, pool: &str) -> Vec<PoolAccount> {
            assert_eq!(pool, "antigravity-oauth");
            [("default", "a@x.com"), ("u2", "b@x.com")].map(|(id, email)| PoolAccount { id: id.into(), email: email.into() }).to_vec()
        }
        async fn token(&self, _: &str, id: &str) -> Result<PoolToken, String> {
            if self.refused == Some(id) {
                return Err("refresh refused".into());
            }
            let email = if id == "default" { "a@x.com" } else { "b@x.com" };
            Ok(PoolToken { access_token: format!("access-{id}"), refresh_token: format!("refresh-{id}"), expires_at_ms: 0, email: email.into() })
        }
    }

    fn agents(files: Arc<Written>, pool: Two) -> (tempfile::TempDir, Arc<Agents>) {
        let dir = tempfile::tempdir().unwrap();
        let agents = Agents::new(crate::agents::AgentsParts {
            refusals: Arc::new(NoRefusals),
            presets: crate::preset::builtin(),
            processes: Arc::new(NoProcesses),
            files,
            fit: crate::mcp::in_process_fit(),
            enabled: Arc::new(|| true),
            changed: Arc::new(|| {}),
            probe_cwd: dir.path().to_path_buf(),
            definitions: dir.path().join("defs"),
            data_dir: dir.path().join("data"),
            temp_dir: dir.path().join("tmp"),
            env: Arc::new(|_| None),
            mcp_bridge: None,
            registry: None,
        });
        agents.bind_account_pool(Arc::new(pool));
        (dir, agents)
    }

    fn preset(id: &str) -> AgentPreset {
        crate::preset::builtin().into_iter().find(|preset| preset.id == id).unwrap()
    }

    /// The home a started program runs under, by its variables.
    fn home_of(program: &Program) -> Option<String> {
        program.env.iter().find(|(name, _)| name == "HOME").map(|(_, home)| home.clone())
    }

    #[tokio::test]
    async fn a_thread_keeps_its_account_until_its_quota_is_spent_then_goes_on_under_the_other() {
        let files = Arc::new(Written::default());
        let (_dir, agents) = agents(files.clone(), Two { refused: None });
        let (cli, thread) = (preset("antigravity-cli"), ThreadId::from("sess_rotation"));
        let first = agents.pooled(&cli, Program::at("agy"), Some(&thread)).await.unwrap();
        let home = home_of(&first).expect("started under an account's home");
        assert!(first.env.contains(&("SSH_TTY".to_owned(), "mixdog-agy-file-auth".to_owned())));
        let token = std::path::Path::new(&home).join(".gemini").join("antigravity-cli").join("antigravity-oauth-token");
        let written: serde_json::Value = serde_json::from_str(&lock(&files.0)[&token]).unwrap();
        let first_email = written["id_token_email"].as_str().unwrap().to_owned();
        assert!(home.ends_with(&home_name(&first_email)), "the token is written in its own account's home");

        let again = agents.pooled(&cli, Program::at("agy"), Some(&thread)).await.unwrap();
        assert_eq!(home_of(&again), Some(home.clone()), "a thread stays on its account");

        assert!(agents.account_spent(&cli, &thread, Some(u64::MAX / 2)).await, "the other account has quota left");
        let moved = agents.pooled(&cli, Program::at("agy"), Some(&thread)).await.unwrap();
        let moved_home = home_of(&moved).unwrap();
        assert_ne!(moved_home, home, "a spent account is passed over");
        let usage = agents.pooled(&cli, Program::default(), None).await.unwrap();
        assert_eq!(home_of(&usage), Some(moved_home.clone()), "the quota shown is of an account with quota left");

        assert!(!agents.account_spent(&cli, &thread, None).await, "no account has quota left");
        assert!(agents.pooled(&cli, Program::at("agy"), Some(&thread)).await.is_ok(), "every account spent still starts the CLI, whose turn fails as spent");
    }

    #[tokio::test]
    async fn an_account_that_cannot_be_signed_in_is_passed_over_and_an_unpooled_preset_runs_as_it_is() {
        let files = Arc::new(Written::default());
        let (_dir, agents) = agents(files, Two { refused: Some("default") });
        let cli = preset("antigravity-cli");
        for n in 0..8 {
            let started = agents.pooled(&cli, Program::at("agy"), Some(&ThreadId::from(format!("sess_{n}")))).await.unwrap();
            assert!(home_of(&started).unwrap().ends_with(&home_name("b@x.com")));
        }
        let official = preset("antigravity");
        let program = Program { path: "server".into(), args: vec!["--x".into()], env: vec![("GEMINI_HOME".into(), "h".into())] };
        assert_eq!(agents.pooled(&official, program.clone(), None).await.unwrap(), program);
    }
}
