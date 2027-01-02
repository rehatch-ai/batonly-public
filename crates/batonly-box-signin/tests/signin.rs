use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex, mpsc};
use std::time::Duration;

use async_trait::async_trait;
use batonly_box_signin::{
    BoxSignIn, BoxSignInConfig, BoxedUpstream, Clock, FileSignInProvider, RefreshOutcome,
    RefreshReport, SharingSignInHome, SignInError, SignInProvider, SignInStart, SignInStatus,
    SignInUpstream, UpstreamContext,
};
use batonly_sandbox::boxed::{
    BoxError, BoxId, BoxLauncher, BoxLimits, NoRealBoxLauncher, SignIn as X0SignIn,
    SignInBoxRequest, SignInBoxResult, SignInContext, SignInState,
};

struct FakeClock {
    now: AtomicU64,
}

impl FakeClock {
    fn new(now: u64) -> Arc<Self> {
        Arc::new(Self {
            now: AtomicU64::new(now),
        })
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }
}

fn limits() -> BoxLimits {
    BoxLimits {
        vcpus: 1,
        memory_mib: 256,
        wall_clock: Duration::from_secs(60),
        max_output_bytes: 1024 * 1024,
        ..BoxLimits::default()
    }
}

fn context_for(manager: &BoxSignIn) -> SignInContext {
    SignInContext {
        friend_folder: manager.folder().work().to_path_buf(),
        settings_home: manager.folder().home().to_path_buf(),
        sign_in_folder: manager.folder().signin().to_path_buf(),
    }
}

fn config() -> BoxSignInConfig {
    BoxSignInConfig {
        default_expiry_ms: 100_000,
        lease_ttl_ms: 50_000,
        lock_wait: Duration::ZERO,
    }
}

fn provider_for(agent: &str, profile: &str, real: &Path) -> Arc<dyn SignInProvider> {
    Arc::new(
        FileSignInProvider::new(
            agent,
            profile,
            vec![real.to_path_buf()],
            ".auth.json",
            "https://example.test/sign-in",
        )
        .unwrap()
        .with_account("owner@example.test"),
    )
}

fn setup() -> (tempfile::TempDir, PathBuf, SharingSignInHome) {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real-settings");
    fs::create_dir_all(&real).unwrap();
    fs::write(real.join(".auth.json"), b"real-owner-signin").unwrap();
    let home = SharingSignInHome::new(tmp.path().join("sharing")).unwrap();
    (tmp, real, home)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LaunchCall {
    agent: String,
    friend_folder: PathBuf,
    settings_home: PathBuf,
    limits: BoxLimits,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SignInCall {
    agent: String,
    friend_folder: PathBuf,
    settings_home: PathBuf,
    signin_folder: PathBuf,
    marker_path: PathBuf,
    limits: BoxLimits,
}

struct RecordingLauncher {
    timed_out: AtomicBool,
    launched: Mutex<Vec<LaunchCall>>,
    sign_ins: Mutex<Vec<SignInCall>>,
    next: AtomicU64,
    write_on_sign_in: Mutex<Option<String>>,
    write_on_launch_path: Mutex<Option<(PathBuf, String)>>,
}

impl RecordingLauncher {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            timed_out: AtomicBool::new(false),
            launched: Mutex::new(Vec::new()),
            sign_ins: Mutex::new(Vec::new()),
            next: AtomicU64::new(0),
            write_on_sign_in: Mutex::new(None),
            write_on_launch_path: Mutex::new(None),
        })
    }

    fn write_on_sign_in(&self, token: &str) {
        *self.write_on_sign_in.lock().unwrap() = Some(token.into());
    }

    fn write_on_launch_to(&self, path: PathBuf, token: &str) {
        *self.write_on_launch_path.lock().unwrap() = Some((path, token.into()));
    }

    fn launched(&self) -> Vec<LaunchCall> {
        self.launched.lock().unwrap().clone()
    }

    fn sign_ins(&self) -> Vec<SignInCall> {
        self.sign_ins.lock().unwrap().clone()
    }
}

#[async_trait]
impl BoxLauncher for RecordingLauncher {
    async fn launch(
        &self,
        agent: &str,
        friend_folder: &Path,
        settings_home: &Path,
        limits: BoxLimits,
    ) -> Result<BoxId, BoxError> {
        self.launched.lock().unwrap().push(LaunchCall {
            agent: agent.to_owned(),
            friend_folder: friend_folder.to_path_buf(),
            settings_home: settings_home.to_path_buf(),
            limits,
        });
        if let Some((path, token)) = self.write_on_launch_path.lock().unwrap().clone() {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(BoxError::Io)?;
            }
            fs::write(path, token.as_bytes()).map_err(BoxError::Io)?;
        }
        let n = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(BoxId::new(format!("fake-box-{n}")))
    }

    fn run_sign_in(&self, request: &SignInBoxRequest<'_>) -> Result<SignInBoxResult, BoxError> {
        self.launched.lock().unwrap().push(LaunchCall {
            agent: request.agent.to_owned(),
            friend_folder: request.friend_folder.to_path_buf(),
            settings_home: request.settings_home.to_path_buf(),
            limits: request.limits,
        });
        self.sign_ins.lock().unwrap().push(SignInCall {
            agent: request.agent.to_owned(),
            friend_folder: request.friend_folder.to_path_buf(),
            settings_home: request.settings_home.to_path_buf(),
            signin_folder: request.signin_folder.to_path_buf(),
            marker_path: request.marker_path.to_path_buf(),
            limits: request.limits,
        });
        let token = self.write_on_sign_in.lock().unwrap().clone();
        if let Some(token) = token {
            if let Some(parent) = request.marker_path.parent() {
                fs::create_dir_all(parent).map_err(BoxError::Io)?;
            }
            fs::write(request.marker_path, token.as_bytes()).map_err(BoxError::Io)?;
        }
        let n = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = n;
        Ok(SignInBoxResult {
            exit_code: Some(0),
            signed_in: (request.signed_in)(),
            timed_out: self.timed_out.load(Ordering::SeqCst),
        })
    }
}

struct FakeUpstream {
    start_calls: AtomicUsize,
    refresh_calls: AtomicUsize,
    fail_first: AtomicBool,
    report: Mutex<RefreshReport>,
}

impl FakeUpstream {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            start_calls: AtomicUsize::new(0),
            refresh_calls: AtomicUsize::new(0),
            fail_first: AtomicBool::new(false),
            report: Mutex::new(RefreshReport {
                account: Some("owner@example.test".into()),
                expires_at_ms: Some(9_000_000),
            }),
        })
    }

    fn refresh_calls(&self) -> usize {
        self.refresh_calls.load(Ordering::SeqCst)
    }
}

impl SignInUpstream for FakeUpstream {
    fn start_sign_in(&self, _ctx: &UpstreamContext<'_>) -> Result<SignInStart, SignInError> {
        self.start_calls.fetch_add(1, Ordering::SeqCst);
        Ok(SignInStart {
            url: "https://example.test/sign-in".into(),
        })
    }

    fn refresh(&self, _ctx: &UpstreamContext<'_>) -> Result<RefreshReport, SignInError> {
        let call = self.refresh_calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail_first.load(Ordering::SeqCst) && call == 1 {
            return Err(SignInError::Upstream("fake refresh failure".into()));
        }
        Ok(self.report.lock().unwrap().clone())
    }
}

struct BlockingUpstream {
    refresh_calls: AtomicUsize,
    state: Mutex<BlockState>,
    entered: Condvar,
    release: Condvar,
    report: RefreshReport,
}

struct BlockState {
    entered: usize,
    released: bool,
}

impl BlockingUpstream {
    fn new(report: RefreshReport) -> Arc<Self> {
        Arc::new(Self {
            refresh_calls: AtomicUsize::new(0),
            state: Mutex::new(BlockState {
                entered: 0,
                released: false,
            }),
            entered: Condvar::new(),
            release: Condvar::new(),
            report,
        })
    }

    fn wait_entered(&self) {
        let mut state = self.state.lock().unwrap();
        while state.entered == 0 {
            state = self.entered.wait(state).unwrap();
        }
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap();
        state.released = true;
        self.release.notify_all();
    }

    fn refresh_calls(&self) -> usize {
        self.refresh_calls.load(Ordering::SeqCst)
    }
}

impl SignInUpstream for BlockingUpstream {
    fn start_sign_in(&self, _ctx: &UpstreamContext<'_>) -> Result<SignInStart, SignInError> {
        Ok(SignInStart {
            url: "https://example.test/sign-in".into(),
        })
    }

    fn refresh(&self, _ctx: &UpstreamContext<'_>) -> Result<RefreshReport, SignInError> {
        self.refresh_calls.fetch_add(1, Ordering::SeqCst);
        let mut state = self.state.lock().unwrap();
        state.entered += 1;
        self.entered.notify_all();
        while !state.released {
            state = self.release.wait(state).unwrap();
        }
        drop(state);
        Ok(self.report.clone())
    }
}

fn scan_tree_contains(root: &Path, needle: &str) -> bool {
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if scan_tree_contains(&path, needle) {
                return true;
            }
        } else if let Ok(bytes) = fs::read(&path)
            && String::from_utf8_lossy(&bytes).contains(needle)
        {
            return true;
        }
    }
    false
}

#[test]
fn folders_are_separate_from_real_settings_and_each_other() {
    let (tmp, real, home) = setup();
    assert!(tmp.path().is_dir());
    let provider = provider_for("claude-code", "claude-code", &real);
    let friend_a = home.folder(provider.as_ref(), "friend-a").unwrap();
    let friend_b = home.folder(provider.as_ref(), "friend-b").unwrap();
    let codex = provider_for("codex", "codex", &real);
    let friend_a_codex = home.folder(codex.as_ref(), "friend-a").unwrap();

    let paths: HashSet<PathBuf> = [
        friend_a.home().to_path_buf(),
        friend_a.signin().to_path_buf(),
        friend_b.home().to_path_buf(),
        friend_a_codex.home().to_path_buf(),
    ]
    .into_iter()
    .collect();
    assert_eq!(paths.len(), 4);
    for path in [
        friend_a.home(),
        friend_a.signin(),
        friend_a.control(),
        friend_a.work(),
        friend_b.home(),
        friend_b.control(),
        friend_b.work(),
        friend_a_codex.home(),
    ] {
        assert!(!path.starts_with(&real), "{path:?}");
        assert!(
            !fs::canonicalize(&real).unwrap().starts_with(path),
            "{path:?}"
        );
    }

    // A root nested under or equal to real settings is refused before it is
    // created on disk.
    let nested = real.join("nested-sharing");
    let nested_home = SharingSignInHome::new(&nested).unwrap();
    assert!(matches!(
        nested_home.folder(provider.as_ref(), "friend-a"),
        Err(SignInError::Invalid(_))
    ));
    assert!(!nested.exists());
    let same = SharingSignInHome::new(&real).unwrap();
    assert!(matches!(
        same.folder(provider.as_ref(), "friend-a"),
        Err(SignInError::Invalid(_))
    ));

    // A real settings path inside the sharing root is also refused.
    let inside_real = home.root().join("real-inside");
    fs::create_dir_all(&inside_real).unwrap();
    let inside_provider = provider_for("claude-code", "claude-code", &inside_real);
    assert!(matches!(
        home.folder(inside_provider.as_ref(), "friend-a"),
        Err(SignInError::Invalid(_))
    ));

    let clock = FakeClock::new(1_000_000);
    let manager = BoxSignIn::open(
        &home,
        provider.clone(),
        "friend-a",
        FakeUpstream::new(),
        clock,
        config(),
    )
    .unwrap();
    assert!(manager.folder().home().is_dir());
    assert!(manager.folder().signin().is_dir());
    assert!(manager.folder().control().is_dir());
    assert!(manager.folder().work().is_dir());
    assert_eq!(
        fs::read(real.join(".auth.json")).unwrap(),
        b"real-owner-signin"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for path in [
            manager.folder().home(),
            manager.folder().signin(),
            manager.folder().control(),
            manager.folder().work(),
        ] {
            let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{path:?}");
        }
        let link = tmp.path().join("linked-sharing");
        std::os::unix::fs::symlink(home.root(), &link).unwrap();
        assert!(SharingSignInHome::new(&link).is_err());
    }
}

#[test]
fn x0_sign_in_requires_the_matching_sharing_home_context() {
    let (_tmp, real, home) = setup();
    let provider = provider_for("claude-code", "claude-code", &real);
    let clock = FakeClock::new(2_000_000);
    let manager = BoxSignIn::open(
        &home,
        provider,
        "friend-a",
        FakeUpstream::new(),
        clock,
        config(),
    )
    .unwrap();
    let wrong = SignInContext {
        friend_folder: manager.folder().work().to_path_buf(),
        settings_home: manager.folder().home().to_path_buf(),
        sign_in_folder: manager.folder().control().to_path_buf(),
    };
    assert!(matches!(
        X0SignIn::state(&manager, &wrong).unwrap_err(),
        BoxError::Invalid(_)
    ));
    assert!(matches!(
        X0SignIn::start(&manager, &wrong).unwrap_err(),
        BoxError::Invalid(_)
    ));
}

#[test]
fn one_time_sign_in_uses_box_and_reports_state_without_token() {
    let (_tmp, real, home) = setup();
    let provider = provider_for("claude-code", "claude-code", &real);
    let launcher = RecordingLauncher::new();
    let clock = FakeClock::new(2_000_000);
    let cfg = config();
    let manager = BoxSignIn::open(
        &home,
        provider.clone(),
        "friend-a",
        Arc::new(BoxedUpstream::new(launcher.clone(), limits())),
        clock.clone(),
        cfg.clone(),
    )
    .unwrap();

    let token = "FAKE-TOKEN-one-time-7f3a9c";
    launcher.write_on_sign_in(token);
    let context = context_for(&manager);
    let start_state = X0SignIn::start(&manager, &context).unwrap();
    assert_eq!(start_state, SignInState::SignedIn);
    let report = manager.report().unwrap();
    match &report.status {
        SignInStatus::SignedIn {
            account,
            expires_at_ms,
        } => {
            assert_eq!(account.as_deref(), Some("owner@example.test"));
            assert_eq!(*expires_at_ms, 2_000_000 + cfg.default_expiry_ms);
        }
        other => panic!("unexpected status: {other:?}"),
    }
    assert_eq!(
        X0SignIn::state(&manager, &context_for(&manager)).unwrap(),
        SignInState::SignedIn
    );

    let calls = launcher.sign_ins();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].agent, "claude-code");
    assert_eq!(calls[0].friend_folder, manager.folder().work());
    assert_eq!(calls[0].settings_home, manager.folder().home());
    assert_eq!(calls[0].signin_folder, manager.folder().signin());
    assert_eq!(
        calls[0].marker_path,
        manager.folder().signin().join(".auth.json")
    );
    // The scratch folders are cleaned after sign-in; the sharing-only
    // sign-in folder keeps the credential for refresh and later friends.
    assert!(!manager.folder().work().join(".auth.json").exists());
    assert!(
        fs::read_dir(manager.folder().work())
            .unwrap()
            .next()
            .is_none()
    );
    assert!(
        fs::read_dir(manager.folder().home())
            .unwrap()
            .next()
            .is_none()
    );
    assert_eq!(
        fs::read_to_string(manager.folder().signin().join(".auth.json")).unwrap(),
        token
    );

    let report_json = serde_json::to_string(&report).unwrap();
    assert!(!report_json.contains(token));
    assert!(!format!("{report:?}").contains(token));
    for entry in fs::read_dir(manager.folder().control()).unwrap() {
        let entry = entry.unwrap();
        let bytes = fs::read(entry.path()).unwrap_or_default();
        assert!(
            !String::from_utf8_lossy(&bytes).contains(token),
            "token leaked into {:?}",
            entry.path()
        );
    }

    // State works even when the marker file cannot be read for content.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let marker = manager.folder().signin().join(".auth.json");
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(matches!(
            manager.report().unwrap().status,
            SignInStatus::SignedIn { .. }
        ));
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
    }

    // With no real box the guard refuses to start the sign-in box and leaves
    // no credential behind.
    let absent = BoxedUpstream::new(Arc::new(NoRealBoxLauncher), limits());
    let refused =
        BoxSignIn::open(&home, provider, "friend-b", Arc::new(absent), clock, cfg).unwrap();
    assert!(matches!(refused.start_sign_in(), Err(SignInError::Box(_))));
    assert!(!refused.folder().signin().join(".auth.json").exists());
    assert_eq!(launcher.launched().len(), 1);
    assert_eq!(
        fs::read(real.join(".auth.json")).unwrap(),
        b"real-owner-signin"
    );
}

#[test]
fn started_sign_in_waits_for_user_then_reports_signed_in_without_token() {
    let (_tmp, real, home) = setup();
    let provider = provider_for("claude-code", "claude-code", &real);
    let clock = FakeClock::new(2_000_000);
    let cfg = config();
    let manager = BoxSignIn::open(
        &home,
        provider,
        "friend-a",
        FakeUpstream::new(),
        clock,
        cfg.clone(),
    )
    .unwrap();
    let start = manager.start_sign_in().unwrap();
    assert_eq!(start.url, "https://example.test/sign-in");
    assert_eq!(
        X0SignIn::state(&manager, &context_for(&manager)).unwrap(),
        SignInState::NeedsAttention
    );
    match &manager.report().unwrap().status {
        SignInStatus::WaitingForUser { url } => assert_eq!(url, "https://example.test/sign-in"),
        other => panic!("unexpected status: {other:?}"),
    }
    let token = "FAKE-TOKEN-waiting-3c7e";
    fs::write(manager.folder().signin().join(".auth.json"), token).unwrap();
    assert_eq!(
        X0SignIn::state(&manager, &context_for(&manager)).unwrap(),
        SignInState::SignedIn
    );
    assert!(!scan_tree_contains(manager.folder().control(), token));
}

#[test]
fn failed_interactive_sign_in_cleans_the_sharing_folder_and_reports_signed_out() {
    let (_tmp, real, home) = setup();
    let provider = provider_for("claude-code", "claude-code", &real);
    let launcher = RecordingLauncher::new();
    let manager = BoxSignIn::open(
        &home,
        provider,
        "friend-a",
        Arc::new(BoxedUpstream::new(launcher.clone(), limits())),
        FakeClock::new(2_000_000),
        config(),
    )
    .unwrap();
    let failed = manager.start_sign_in().unwrap_err();
    assert!(matches!(failed, SignInError::Canceled));
    launcher.timed_out.store(true, Ordering::SeqCst);
    assert!(matches!(
        manager.start_sign_in(),
        Err(SignInError::TimedOut)
    ));
    assert_eq!(manager.report().unwrap().status, SignInStatus::SignedOut);
    assert!(!manager.folder().signin().join(".auth.json").exists());
    assert!(
        fs::read_dir(manager.folder().signin())
            .unwrap()
            .next()
            .is_none()
    );
    assert_eq!(launcher.sign_ins().len(), 2);
    assert_eq!(
        fs::read(real.join(".auth.json")).unwrap(),
        b"real-owner-signin"
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn expired_refresh_runs_one_writer_and_cleans_the_lease() {
    let (_tmp, real, home) = setup();
    let provider = provider_for("claude-code", "claude-code", &real);
    let clock = FakeClock::new(1_000_000);
    let report = RefreshReport {
        account: Some("owner@example.test".into()),
        expires_at_ms: Some(5_000_000),
    };
    let upstream = BlockingUpstream::new(report);
    let manager = Arc::new(
        BoxSignIn::open(
            &home,
            provider,
            "friend-a",
            upstream.clone(),
            clock,
            config(),
        )
        .unwrap(),
    );
    let marker = manager.folder().signin().join(".auth.json");
    let token = "FAKE-TOKEN-refresh-9b2d";
    fs::write(&marker, token).unwrap();
    assert!(matches!(
        manager.report().unwrap().status,
        SignInStatus::SignedIn { .. }
    ));

    let expired = manager.force_expire().unwrap();
    assert_eq!(
        expired.status,
        SignInStatus::Expired {
            account: Some("owner@example.test".into()),
            expires_at_ms: 1_000_000
        }
    );
    assert_eq!(fs::read_to_string(&marker).unwrap(), token);

    // A lease left by a crashed writer is replaced by the next holder.
    fs::write(
        manager.folder().control().join("refresh.lease"),
        r#"{"holder":"dead","purpose":"refresh","acquired_at_ms":1,"expires_at_ms":2}"#,
    )
    .unwrap();

    let barrier = Arc::new(Barrier::new(9));
    let (tx, rx) = mpsc::channel();
    let mut handles = Vec::new();
    for _ in 0..8 {
        let manager = manager.clone();
        let barrier = barrier.clone();
        let tx = tx.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            tx.send(manager.refresh_if_needed()).unwrap();
        }));
    }
    barrier.wait();
    upstream.wait_entered();

    let during = manager.report().unwrap();
    assert!(during.refresh_in_progress);
    assert!(matches!(manager.sign_out(), Err(SignInError::Busy)));
    assert!(matches!(manager.force_expire(), Err(SignInError::Busy)));

    let mut busy = 0;
    for _ in 0..7 {
        let result = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("another caller returned");
        assert!(
            matches!(result, Ok(RefreshOutcome::AlreadyRefreshing)),
            "unexpected outcome: {result:?}"
        );
        busy += 1;
    }
    assert_eq!(busy, 7);

    upstream.release();
    let last = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the writer returned");
    assert!(
        matches!(
            last,
            Ok(RefreshOutcome::Refreshed {
                ref account,
                expires_at_ms: 5_000_000
            }) if account.as_deref() == Some("owner@example.test")
        ),
        "unexpected writer outcome: {last:?}"
    );
    drop(rx);
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(upstream.refresh_calls(), 1);

    let after = manager.report().unwrap();
    assert!(!after.refresh_in_progress);
    assert_eq!(
        after.status,
        SignInStatus::SignedIn {
            account: Some("owner@example.test".into()),
            expires_at_ms: 5_000_000
        }
    );
    assert_eq!(
        manager.refresh_if_needed().unwrap(),
        RefreshOutcome::NotNeeded
    );
    assert_eq!(upstream.refresh_calls(), 1);
    assert!(!manager.folder().control().join("refresh.lease").exists());
    assert_eq!(fs::read_to_string(&marker).unwrap(), token);
    assert!(!scan_tree_contains(manager.folder().control(), token));
}

#[test]
fn refresh_failure_releases_the_lock_and_can_retry() {
    let (_tmp, real, home) = setup();
    let provider = provider_for("claude-code", "claude-code", &real);
    let upstream = FakeUpstream::new();
    upstream.fail_first.store(true, Ordering::SeqCst);
    let clock = FakeClock::new(1_000_000);
    let manager = BoxSignIn::open(
        &home,
        provider.clone(),
        "friend-a",
        upstream.clone(),
        clock.clone(),
        config(),
    )
    .unwrap();
    fs::write(
        manager.folder().signin().join(".auth.json"),
        "FAKE-TOKEN-flaky",
    )
    .unwrap();
    manager.force_expire().unwrap();
    let failed = manager.refresh_if_needed().unwrap_err();
    assert!(matches!(failed, SignInError::Upstream(_)));
    assert_eq!(upstream.refresh_calls(), 1);
    assert!(!manager.folder().control().join("refresh.lease").exists());
    assert!(matches!(
        manager.report().unwrap().status,
        SignInStatus::Expired { .. }
    ));

    let retried = manager.refresh_if_needed().unwrap();
    assert_eq!(
        retried,
        RefreshOutcome::Refreshed {
            account: Some("owner@example.test".into()),
            expires_at_ms: 9_000_000
        }
    );
    assert_eq!(upstream.refresh_calls(), 2);

    let empty = BoxSignIn::open(
        &home,
        provider,
        "friend-b",
        FakeUpstream::new(),
        clock,
        config(),
    )
    .unwrap();
    assert!(matches!(
        empty.refresh_if_needed(),
        Err(SignInError::NotSignedIn)
    ));
    assert!(matches!(
        empty.force_expire(),
        Err(SignInError::NotSignedIn)
    ));
}

#[test]
fn sign_out_and_teardown_clean_only_their_own_folder() {
    let (_tmp, real, home) = setup();
    let provider = provider_for("claude-code", "claude-code", &real);
    let clock = FakeClock::new(3_000_000);
    let manager_a = BoxSignIn::open(
        &home,
        provider.clone(),
        "friend-a",
        FakeUpstream::new(),
        clock.clone(),
        config(),
    )
    .unwrap();
    let manager_b = BoxSignIn::open(
        &home,
        provider,
        "friend-b",
        FakeUpstream::new(),
        clock,
        config(),
    )
    .unwrap();
    let token_a = "FAKE-TOKEN-signout-a";
    let token_b = "FAKE-TOKEN-keep-b";
    fs::write(manager_a.folder().signin().join(".auth.json"), token_a).unwrap();
    fs::write(manager_b.folder().signin().join(".auth.json"), token_b).unwrap();
    assert!(matches!(
        manager_b.report().unwrap().status,
        SignInStatus::SignedIn { .. }
    ));

    let container_a = manager_a.folder().container().to_path_buf();
    let home_a = manager_a.folder().home().to_path_buf();
    let signin_a = manager_a.folder().signin().to_path_buf();
    manager_a.sign_out().unwrap();
    assert_eq!(manager_a.report().unwrap().status, SignInStatus::SignedOut);
    assert!(home_a.is_dir());
    assert!(fs::read_dir(&home_a).unwrap().next().is_none());
    assert!(signin_a.is_dir());
    assert!(fs::read_dir(&signin_a).unwrap().next().is_none());
    assert!(!scan_tree_contains(&container_a, token_a));
    assert!(!manager_a.folder().control().join("refresh.lease").exists());
    for entry in fs::read_dir(manager_a.folder().control()).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with(".tmp-"), "leftover temp file: {name}");
    }
    assert_eq!(
        fs::read_to_string(manager_b.folder().signin().join(".auth.json")).unwrap(),
        token_b
    );
    assert!(matches!(
        manager_b.report().unwrap().status,
        SignInStatus::SignedIn { .. }
    ));

    let token_a2 = "FAKE-TOKEN-signin-again";
    fs::write(manager_a.folder().signin().join(".auth.json"), token_a2).unwrap();
    assert!(matches!(
        manager_a.report().unwrap().status,
        SignInStatus::SignedIn { .. }
    ));

    let container_b = manager_b.folder().container().to_path_buf();
    manager_a.teardown().unwrap();
    assert!(!container_a.exists());
    assert!(container_b.exists());
    assert_eq!(
        fs::read_to_string(manager_b.folder().signin().join(".auth.json")).unwrap(),
        token_b
    );
    assert_eq!(
        fs::read(real.join(".auth.json")).unwrap(),
        b"real-owner-signin"
    );
    assert!(!scan_tree_contains(home.root(), token_a));
    assert!(!scan_tree_contains(home.root(), token_a2));
}

#[test]
fn boxed_refresh_launches_box_and_updates_expiry_without_token() {
    let (_tmp, real, home) = setup();
    let provider = provider_for("claude-code", "claude-code", &real);
    let launcher = RecordingLauncher::new();
    let clock = FakeClock::new(2_000_000);
    let cfg = config();
    let manager = BoxSignIn::open(
        &home,
        provider,
        "friend-a",
        Arc::new(BoxedUpstream::new(launcher.clone(), limits())),
        clock,
        cfg.clone(),
    )
    .unwrap();
    launcher.write_on_sign_in("FAKE-TOKEN-box-first");
    manager.start_sign_in().unwrap();
    let marker = manager.folder().signin().join(".auth.json");
    let first_token = "FAKE-TOKEN-box-first";
    assert_eq!(fs::read_to_string(&marker).unwrap(), first_token);
    assert!(matches!(
        manager.report().unwrap().status,
        SignInStatus::SignedIn { .. }
    ));
    manager.force_expire().unwrap();
    let refreshed_token = "FAKE-TOKEN-box-refresh-2";
    launcher.write_on_launch_to(marker.clone(), refreshed_token);
    let outcome = manager.refresh_if_needed().unwrap();
    assert_eq!(
        outcome,
        RefreshOutcome::Refreshed {
            account: Some("owner@example.test".into()),
            expires_at_ms: 2_000_000 + cfg.default_expiry_ms
        }
    );
    let calls = launcher.launched();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].settings_home, manager.folder().home());
    assert_eq!(calls[1].friend_folder, manager.folder().work());
    assert_eq!(calls[1].agent, "claude-code");
    assert_eq!(fs::read_to_string(&marker).unwrap(), refreshed_token);
    let after = manager.report().unwrap();
    assert_eq!(
        after.status,
        SignInStatus::SignedIn {
            account: Some("owner@example.test".into()),
            expires_at_ms: 2_000_000 + cfg.default_expiry_ms
        }
    );
    assert!(!scan_tree_contains(manager.folder().control(), first_token));
    assert!(!scan_tree_contains(
        manager.folder().control(),
        refreshed_token
    ));
    assert_eq!(
        fs::read(real.join(".auth.json")).unwrap(),
        b"real-owner-signin"
    );
}

#[test]
fn starting_sign_in_again_clears_the_old_home() {
    let (_tmp, real, home) = setup();
    let provider = provider_for("claude-code", "claude-code", &real);
    let manager = BoxSignIn::open(
        &home,
        provider,
        "friend-a",
        FakeUpstream::new(),
        FakeClock::new(5_000_000),
        config(),
    )
    .unwrap();
    let marker = manager.folder().signin().join(".auth.json");
    let old_token = "FAKE-TOKEN-old-signin-cleared";
    fs::write(&marker, old_token).unwrap();
    assert!(matches!(
        manager.report().unwrap().status,
        SignInStatus::SignedIn { .. }
    ));
    manager.start_sign_in().unwrap();
    assert!(!marker.exists());
    assert!(
        fs::read_dir(manager.folder().signin())
            .unwrap()
            .next()
            .is_none()
    );
    assert!(
        fs::read_dir(manager.folder().home())
            .unwrap()
            .next()
            .is_none()
    );
    assert!(matches!(
        manager.report().unwrap().status,
        SignInStatus::WaitingForUser { .. }
    ));
    assert!(!scan_tree_contains(manager.folder().container(), old_token));
}

#[cfg(unix)]
#[test]
fn symlinked_marker_is_refused_and_sign_out_does_not_follow_it() {
    let (_tmp, real, home) = setup();
    let provider = provider_for("claude-code", "claude-code", &real);
    let manager = BoxSignIn::open(
        &home,
        provider,
        "friend-a",
        FakeUpstream::new(),
        FakeClock::new(4_000_000),
        config(),
    )
    .unwrap();
    let marker = manager.folder().signin().join(".auth.json");
    std::os::unix::fs::symlink(real.join(".auth.json"), &marker).unwrap();
    assert_eq!(manager.report().unwrap().status, SignInStatus::SignedOut);
    manager.sign_out().unwrap();
    assert!(!marker.exists());
    assert_eq!(
        fs::read(real.join(".auth.json")).unwrap(),
        b"real-owner-signin"
    );
}
