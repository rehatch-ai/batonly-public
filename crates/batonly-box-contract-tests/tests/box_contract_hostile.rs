//! X14: contract and hostile tests for the boxed-agent stack.
//!
//! A focused module beside the slices it checks: it drives the shared X0 fakes
//! and interfaces, the Claude Code and Codex runners, the loopback network
//! gate, the sharing sign-in folder manager, skills, friend folders, the
//! automatic task-run core and sealed/opened friend files. Every hostile case
//! asserts refusal or fail-closed behaviour, and every wait has a short bound.

#![allow(clippy::too_many_lines)]

mod fakes {
    use std::time::Duration;

    use batonly_sandbox::boxed::fake::{
        FakeBoxLauncher, FakeGate, FakeSignIn, FakeSkills, FakeTaskRunner,
    };
    use batonly_sandbox::boxed::{
        BoxError, BoxLauncher, BoxLimits, GatePort, HAS_REAL_BOX, NetworkGate, NoRealBoxLauncher,
        SignIn, SignInContext, SignInState, Skill, Skills, TaskFile, TaskRecord, TaskResult,
        TaskRunner, require_real_box,
    };

    #[tokio::test]
    async fn shared_fakes_keep_the_interface_contracts() {
        // Box limits are validated before a launch; zero/out-of-range fail.
        assert!(BoxLimits::default().check().is_ok());
        for limits in [
            BoxLimits {
                vcpus: 0,
                ..BoxLimits::default()
            },
            BoxLimits {
                vcpus: 9,
                ..BoxLimits::default()
            },
            BoxLimits {
                memory_mib: 255,
                ..BoxLimits::default()
            },
            BoxLimits {
                memory_mib: 16_385,
                ..BoxLimits::default()
            },
            BoxLimits {
                wall_clock: Duration::ZERO,
                ..BoxLimits::default()
            },
            BoxLimits {
                max_output_bytes: 0,
                ..BoxLimits::default()
            },
        ] {
            assert!(matches!(limits.check(), Err(BoxError::Invalid(_))));
        }
        assert!(GatePort::new(0).is_err());
        assert_eq!(GatePort::new(18_080).unwrap().get(), 18_080);

        let launcher = FakeBoxLauncher::new();
        let limits = BoxLimits::default();
        assert_eq!(
            launcher
                .launch(
                    "claude",
                    std::path::Path::new("/friends/ada"),
                    std::path::Path::new("/settings/ada"),
                    limits,
                )
                .await
                .unwrap()
                .as_str(),
            "fake-box-1"
        );
        assert_eq!(launcher.calls().len(), 1);

        let gate = FakeGate::new(18_081);
        let hosts = vec!["api.anthropic.com".to_owned()];
        assert_eq!(gate.open(&hosts).unwrap(), GatePort::new(18_081).unwrap());
        assert_eq!(gate.calls(), vec![hosts.clone()]);
        assert!(matches!(gate.open(&[]), Err(BoxError::HostNotAllowed(_))));
        assert_eq!(gate.calls().len(), 2, "refused empty list still recorded");

        let sign_in = FakeSignIn::new(SignInState::SignedOut);
        let sign_in_context = SignInContext {
            friend_folder: "/friends/ada".into(),
            settings_home: "/settings/ada".into(),
            sign_in_folder: "/signin/ada".into(),
        };
        assert_eq!(
            sign_in.state(&sign_in_context).unwrap(),
            SignInState::SignedOut
        );
        assert_eq!(
            sign_in.start(&sign_in_context).unwrap(),
            SignInState::SignedIn
        );
        assert_eq!(sign_in.starts(), 1);

        let fake_skills = FakeSkills::new(
            vec![Skill {
                id: "tone".into(),
                name: "Calm tone".into(),
                switched_on: true,
            }],
            Some("/skills/on".into()),
        );
        assert_eq!(fake_skills.list().unwrap().len(), 1);
        assert_eq!(
            fake_skills.switched_on_folder().unwrap(),
            Some(std::path::PathBuf::from("/skills/on"))
        );
        fake_skills
            .set_switched_on_folder(std::path::Path::new("/skills/new"))
            .unwrap();
        assert_eq!(
            fake_skills.switched_on_folder().unwrap(),
            Some(std::path::PathBuf::from("/skills/new"))
        );

        let result = TaskResult {
            answer: "done".into(),
            files: vec![TaskFile::new("result.txt", b"ok".to_vec())],
            record: TaskRecord {
                id: "task-1".into(),
                summary: "ok".into(),
            },
        };
        let fake_runner = FakeTaskRunner::new(result.clone());
        let input = vec![TaskFile::new("note.txt", b"hi".to_vec())];
        assert_eq!(fake_runner.run("do it", &input).await.unwrap(), result);
        assert_eq!(fake_runner.calls().len(), 1);
        assert_eq!(fake_runner.calls()[0].text, "do it");
        assert_eq!(fake_runner.calls()[0].files, input);

        // No real box always refuses, regardless of the platform.
        let err = NoRealBoxLauncher
            .launch(
                "claude",
                std::path::Path::new("/friends/ada"),
                std::path::Path::new("/settings/ada"),
                limits,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, BoxError::NoRealBox));
        #[cfg(target_os = "macos")]
        {
            const { assert!(HAS_REAL_BOX) };
            assert!(require_real_box().is_ok());
        }
        #[cfg(not(target_os = "macos"))]
        {
            const { assert!(!HAS_REAL_BOX) };
            assert!(matches!(require_real_box(), Err(BoxError::NoRealBox)));
        }
    }
}

mod sealed_files {
    use batonly_core::blob::{BlobCryptoError, BlobRef, BlobSecret};
    use batonly_core::file::{FriendFileLimits, FriendFileOpener, FriendFileSealer};
    use batonly_core::types::{Timestamp, Uuid7, b64u_encode};

    fn fixed_ref(secret: &BlobSecret) -> BlobRef {
        let id: Uuid7 = "019a7a3e-6000-7000-8000-0000000000c1"
            .parse()
            .expect("uuid");
        secret.to_ref(&id, Timestamp::from_unix_millis(1_794_492_150_000))
    }

    fn open_chunks(
        ciphertext: &[u8],
        reference: &BlobRef,
        limits: &FriendFileLimits,
    ) -> Result<Vec<u8>, BlobCryptoError> {
        let mut opener = FriendFileOpener::new(reference, limits)?;
        let mut out = Vec::new();
        for chunk in ciphertext.chunks(37) {
            opener.update(chunk, &mut out)?;
        }
        opener.finish(&mut out)?;
        Ok(out)
    }

    #[test]
    fn sealed_files_open_only_with_matching_reference_and_bounded_ciphertext() {
        let limits = FriendFileLimits {
            max_file_bytes: 1024,
            ..FriendFileLimits::STANDARD
        };
        let plaintext: Vec<u8> = (0..900_u32)
            .map(|i| u8::try_from((i * 29 + 7) % 256).expect("byte"))
            .collect();
        let mut ciphertext = Vec::new();
        let mut sealer = FriendFileSealer::new(&limits).expect("sealer");
        for chunk in plaintext.chunks(41) {
            sealer.update(chunk, &mut ciphertext).expect("within cap");
        }
        let secret = sealer.finish(&mut ciphertext).expect("finish");
        assert_eq!(secret.size, 900);
        let reference = fixed_ref(&secret);
        assert_eq!(
            open_chunks(&ciphertext, &reference, &limits).expect("open"),
            plaintext
        );

        // A single flipped ciphertext byte fails authentication.
        let mut tampered = ciphertext.clone();
        tampered[30] ^= 1;
        assert_eq!(
            open_chunks(&tampered, &reference, &limits),
            Err(BlobCryptoError::Decrypt)
        );
        // A different content key cannot open the sealed file.
        let mut wrong_key = reference.clone();
        wrong_key.key = b64u_encode([7_u8; 32]);
        assert_eq!(
            open_chunks(&ciphertext, &wrong_key, &limits),
            Err(BlobCryptoError::Decrypt)
        );
        // A changed plaintext hash is refused after every chunk authenticates.
        let mut wrong_hash = reference.clone();
        wrong_hash.sha256 = b64u_encode([0_u8; 32]);
        assert_eq!(
            open_chunks(&ciphertext, &wrong_hash, &limits),
            Err(BlobCryptoError::Integrity)
        );
        // Truncated and extended ciphertext are refused, as is malformed alg.
        assert_eq!(
            open_chunks(&ciphertext[..ciphertext.len() - 1], &reference, &limits),
            Err(BlobCryptoError::Decrypt)
        );
        let mut extended = ciphertext.clone();
        extended.push(0);
        assert_eq!(
            open_chunks(&extended, &reference, &limits),
            Err(BlobCryptoError::Decrypt)
        );
        let mut bad_alg = reference.clone();
        bad_alg.alg = "not-our-format".into();
        assert!(matches!(
            FriendFileOpener::new(&bad_alg, &limits),
            Err(BlobCryptoError::Malformed(_))
        ));

        // A reference over the caller's cap fails before reading ciphertext.
        let small = FriendFileLimits {
            max_file_bytes: 899,
            ..FriendFileLimits::STANDARD
        };
        assert!(matches!(
            FriendFileOpener::new(&reference, &small),
            Err(BlobCryptoError::TooLarge)
        ));
        // A sealer refuses one byte over the cap and writes nothing for it.
        let mut over = Vec::new();
        let mut sealer = FriendFileSealer::new(&limits).expect("sealer");
        assert_eq!(
            sealer.update(&vec![0_u8; 1025], &mut over),
            Err(BlobCryptoError::TooLarge)
        );
        assert_eq!(over.len(), 0);
        assert_eq!(sealer.size(), 0);
    }
}

mod gate {
    use std::io::{Read as _, Write as _};
    use std::net::{Shutdown, TcpStream};
    use std::time::{Duration, Instant};

    use batonly_network_gate::{
        Agent, AllowedHost, GateError, LocalGate, NetworkGate, allowed_hosts_for_agent,
        is_public_ip, normalize_host, parse_connect_target,
    };

    fn exchange(port: u16, request: &[u8], close_write: bool) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect gate");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("read timeout");
        stream.write_all(request).expect("write request");
        if close_write {
            let _ = stream.shutdown(Shutdown::Write);
        }
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    }

    fn assert_gate_port_closed(port: u16) {
        let addr = format!("127.0.0.1:{port}").parse().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match TcpStream::connect_timeout(&addr, Duration::from_millis(200)) {
                Err(_) => return,
                Ok(mut stream) => {
                    // A sibling test that forked a child while the gate was open
                    // can leave the close-on-exec listener fd inherited until
                    // that child execs. The kernel then completes a handshake
                    // into the inherited backlog, but nothing accepts or serves
                    // bytes from the stopped gate. Require no response, then
                    // wait briefly for the inherited fd to close.
                    stream
                        .set_read_timeout(Some(Duration::from_millis(100)))
                        .expect("read timeout");
                    let _ = stream.write_all(b"CONNECT evil.example:443 HTTP/1.1\r\n\r\n");
                    let mut byte = [0_u8; 1];
                    if let Ok(n) = stream.read(&mut byte) {
                        assert_eq!(n, 0, "gate served bytes after stop");
                    }
                    assert!(
                        Instant::now() < deadline,
                        "the gate port still accepted connections after stop"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    #[test]
    fn gate_refuses_bad_allowlists_plain_http_and_tls_without_leaking_bytes() {
        assert_eq!(
            normalize_host("API.Anthropic.COM.").unwrap(),
            "api.anthropic.com"
        );
        assert_eq!(
            parse_connect_target("API.Anthropic.COM.:443").unwrap(),
            ("api.anthropic.com".to_owned(), 443)
        );
        assert!(parse_connect_target("api.anthropic.com:8443").is_err());
        assert!(is_public_ip("93.184.216.34".parse().unwrap()));
        assert!(!is_public_ip("127.0.0.1".parse().unwrap()));
        let claude = allowed_hosts_for_agent(Agent::ClaudeCode);
        assert!(claude.iter().any(|h| h.0 == "platform.claude.com"));
        assert!(claude.iter().all(|h| !h.0.contains('*')));

        let gate = LocalGate::new();
        assert!(matches!(gate.open(&[]), Err(GateError::InvalidHost(_))));
        for bad in [
            "*.anthropic.com",
            "127.0.0.1",
            "localhost",
            "user@api.anthropic.com",
            "api.anthropic.com/path",
            "api.anthropic.com:443",
            "api..anthropic.com",
            "a b.com",
        ] {
            assert!(
                matches!(
                    gate.open(&[AllowedHost::new(bad)]),
                    Err(GateError::InvalidHost(_))
                ),
                "{bad}"
            );
        }

        let allowed = [
            AllowedHost::new("API.Anthropic.COM."),
            AllowedHost::new("api.openai.com"),
        ];
        let port = gate.open(&allowed).expect("open gate").0;
        assert!(port > 0);
        assert_eq!(gate.open(&allowed).unwrap().0, port, "same set reused");
        assert!(matches!(
            gate.open(&[AllowedHost::new("chatgpt.com")]),
            Err(GateError::Failed(_))
        ));

        let cases: &[(&str, &[u8], &str, &str)] = &[
            (
                "plain HTTP proxy",
                b"GET http://api.anthropic.com/CANARY_PATH?x=CANARY_QUERY HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n",
                "HTTP/1.1 405",
                "only_connect_allowed",
            ),
            (
                "TLS bytes without CONNECT",
                b"\x16\x03\x01CANARY_TLS\r\n\r\n",
                "HTTP/1.1 400",
                "malformed_request_line",
            ),
            (
                "suffix lookalike",
                b"CONNECT api.anthropic.com.evil.example:443 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 403",
                "host_not_allowlisted",
            ),
            (
                "not allowlisted",
                b"CONNECT evil.example:443 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 403",
                "host_not_allowlisted",
            ),
            (
                "wrong port",
                b"CONNECT api.anthropic.com:80 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 403",
                "port_not_allowed",
            ),
            (
                "ip literal",
                b"CONNECT 127.0.0.1:443 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 403",
                "ip_literal_forbidden",
            ),
            (
                "ipv6 target",
                b"CONNECT [::1]:443 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 400",
                "invalid_target",
            ),
            (
                "wildcard target",
                b"CONNECT *.anthropic.com:443 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 403",
                "wildcard_forbidden",
            ),
            (
                "pipelined body",
                b"CONNECT api.anthropic.com:443 HTTP/1.1\r\n\r\nEARLY",
                "HTTP/1.1 400",
                "unexpected_body",
            ),
        ];
        for (name, request, status, reason) in cases {
            let response = exchange(port, request, false);
            assert!(response.starts_with(status), "{name}: {response:?}");
            assert!(response.contains(reason), "{name}: {response:?}");
        }

        let oversized = format!(
            "CONNECT api.anthropic.com:443 HTTP/1.1\r\nX: {}\r\n\r\n",
            "a".repeat(17_000)
        );
        let response = exchange(port, oversized.as_bytes(), false);
        assert!(response.starts_with("HTTP/1.1 400"), "{response:?}");
        assert!(response.contains("header_too_large"), "{response:?}");

        let incomplete = exchange(port, b"CONNECT api.anthropic.com", true);
        assert!(incomplete.starts_with("HTTP/1.1 400"), "{incomplete:?}");
        assert!(incomplete.contains("incomplete_request"), "{incomplete:?}");

        gate.stop().expect("stop gate");
        assert_eq!(gate.port(), None);
        assert_gate_port_closed(port);

        let serialized = serde_json::to_string(&gate.events()).unwrap();
        assert!(!serialized.contains("CANARY_PATH"));
        assert!(!serialized.contains("CANARY_QUERY"));
        assert!(!serialized.contains("CANARY_TLS"));
        assert!(!serialized.contains("EARLY"));
        for host in ["evil.example", "api.anthropic.com.evil.example"] {
            assert!(
                gate.refused_hosts().iter().any(|h| h == host),
                "{host}: {:?}",
                gate.refused_hosts()
            );
        }
        assert!(
            gate.refusals()
                .iter()
                .any(|event| event.reason == "ip_literal_forbidden")
        );
    }
}

mod signin {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use batonly_box_signin::{
        BoxSignIn, BoxSignInConfig, BoxedUpstream, Clock, FileSignInProvider, RefreshReport,
        SharingSignInHome, SignInError, SignInProvider, SignInStart, SignInStatus, SignInUpstream,
        UpstreamContext,
    };
    use batonly_sandbox::boxed::{
        BoxError, BoxLimits, NoRealBoxLauncher, SignIn as X0SignIn, SignInContext, SignInState,
    };

    struct TestClock(AtomicU64);

    impl TestClock {
        fn new(ms: u64) -> Arc<Self> {
            Arc::new(Self(AtomicU64::new(ms)))
        }
    }

    impl Clock for TestClock {
        fn now_ms(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    struct TestUpstream;

    impl SignInUpstream for TestUpstream {
        fn start_sign_in(&self, _ctx: &UpstreamContext<'_>) -> Result<SignInStart, SignInError> {
            Ok(SignInStart {
                url: "https://example.test/sign-in".into(),
            })
        }

        fn refresh(&self, _ctx: &UpstreamContext<'_>) -> Result<RefreshReport, SignInError> {
            Ok(RefreshReport {
                account: Some("owner@example.test".into()),
                expires_at_ms: Some(9_000_000),
            })
        }
    }

    fn config() -> BoxSignInConfig {
        BoxSignInConfig {
            default_expiry_ms: 100_000,
            lease_ttl_ms: 50_000,
            lock_wait: Duration::ZERO,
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

    fn provider(real: &Path) -> Arc<dyn SignInProvider> {
        Arc::new(
            FileSignInProvider::new(
                "claude-code",
                "claude-code",
                vec![real.to_path_buf()],
                ".auth.json",
                "https://example.test/sign-in",
            )
            .expect("provider")
            .with_account("owner@example.test"),
        )
    }

    fn setup() -> (tempfile::TempDir, PathBuf, SharingSignInHome) {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real-settings");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join(".auth.json"), b"REAL-OWNER-SIGNIN").unwrap();
        let home = SharingSignInHome::new(tmp.path().join("sharing")).unwrap();
        (tmp, real, home)
    }

    #[test]
    fn signin_layout_refuses_traversal_overlap_and_unsafe_provider_paths() {
        let (tmp, real, home) = setup();
        assert!(tmp.path().is_dir());
        let provider_a = provider(&real);
        for bad in ["", ".", "..", "../escape", "a/b", "a\\b", "a b", "a:b"] {
            assert!(home.folder(provider_a.as_ref(), bad).is_err(), "{bad:?}");
        }
        for bad in ["../x", "/abs/auth.json", "."] {
            assert!(
                FileSignInProvider::new(
                    "claude-code",
                    "claude-code",
                    vec![real.clone()],
                    bad,
                    "https://example.test/sign-in",
                )
                .is_err(),
                "{bad:?}"
            );
        }
        assert!(
            FileSignInProvider::new(
                "claude-code",
                "../profile",
                vec![real.clone()],
                ".auth.json",
                "https://example.test/sign-in",
            )
            .is_err()
        );
        assert!(
            FileSignInProvider::new(
                "bad agent",
                "claude-code",
                vec![real.clone()],
                ".auth.json",
                "https://example.test/sign-in",
            )
            .is_err()
        );
        assert!(
            FileSignInProvider::new(
                "claude-code",
                "claude-code",
                vec![real.clone()],
                ".auth.json",
                "",
            )
            .is_err()
        );

        // A root nested under or equal to real settings is refused by folder().
        let nested = SharingSignInHome::new(real.join("nested-sharing")).unwrap();
        assert!(nested.folder(provider_a.as_ref(), "friend-a").is_err());
        assert!(!real.join("nested-sharing").exists());
        let same = SharingSignInHome::new(&real).unwrap();
        assert!(same.folder(provider_a.as_ref(), "friend-a").is_err());

        // A real settings folder inside the sharing root is refused too.
        let inside_real = home.root().join("real-inside");
        fs::create_dir_all(&inside_real).unwrap();
        let inside_provider = provider(&inside_real);
        assert!(home.folder(inside_provider.as_ref(), "friend-a").is_err());
        assert_eq!(
            fs::read(real.join(".auth.json")).unwrap(),
            b"REAL-OWNER-SIGNIN"
        );

        #[cfg(unix)]
        {
            let link = tmp.path().join("linked-sharing");
            std::os::unix::fs::symlink(home.root(), &link).unwrap();
            assert!(SharingSignInHome::new(&link).is_err());
        }
    }

    #[test]
    fn signin_without_real_box_refuses_and_never_store_or_touch_the_token() {
        let (_tmp, real, home) = setup();
        let provider_a = provider(&real);
        let manager = BoxSignIn::open(
            &home,
            provider_a.clone(),
            "friend-a",
            Arc::new(BoxedUpstream::new(Arc::new(NoRealBoxLauncher), limits())),
            TestClock::new(1_000_000),
            config(),
        )
        .unwrap();

        let refused = manager.start_sign_in().unwrap_err();
        assert!(
            matches!(refused, SignInError::Box(BoxError::NoRealBox)),
            "{refused:?}"
        );
        assert!(matches!(
            manager.report().unwrap().status,
            SignInStatus::SignedOut
        ));
        assert_eq!(
            fs::read(real.join(".auth.json")).unwrap(),
            b"REAL-OWNER-SIGNIN"
        );

        // A planted token visible to the provider is reported as labels only
        // and never appears in control state or the serialized report.
        let token = "FAKE-TOKEN-signin-canary-7a3f";
        fs::write(manager.folder().signin().join(".auth.json"), token).unwrap();
        assert!(!manager.folder().home().join(".auth.json").exists());
        let report = manager.report().unwrap();
        assert!(matches!(report.status, SignInStatus::SignedIn { .. }));
        let report_json = serde_json::to_string(&report).unwrap();
        assert!(!report_json.contains(token));
        for entry in fs::read_dir(manager.folder().control()).unwrap() {
            let entry = entry.unwrap();
            let bytes = fs::read(entry.path()).unwrap_or_default();
            assert!(!String::from_utf8_lossy(&bytes).contains(token));
        }
        // Starting again clears the old sign-in marker before the box refuses.
        let again = manager.start_sign_in().unwrap_err();
        assert!(
            matches!(again, SignInError::Box(BoxError::NoRealBox)),
            "{again:?}"
        );
        assert!(!manager.folder().signin().join(".auth.json").exists());
        assert!(!manager.folder().home().join(".auth.json").exists());
        assert_eq!(
            fs::read(real.join(".auth.json")).unwrap(),
            b"REAL-OWNER-SIGNIN"
        );

        let unsigned = BoxSignIn::open(
            &home,
            provider_a,
            "friend-b",
            Arc::new(TestUpstream),
            TestClock::new(2_000_000),
            config(),
        )
        .unwrap();
        assert!(matches!(
            unsigned.refresh_if_needed(),
            Err(SignInError::NotSignedIn)
        ));
        assert!(matches!(
            unsigned.force_expire(),
            Err(SignInError::NotSignedIn)
        ));
        let sign_in_context = SignInContext {
            friend_folder: unsigned.folder().work().to_path_buf(),
            settings_home: unsigned.folder().home().to_path_buf(),
            sign_in_folder: unsigned.folder().signin().to_path_buf(),
        };
        let state = X0SignIn::state(&unsigned, &sign_in_context).unwrap();
        assert_eq!(state, SignInState::SignedOut);
    }

    fn acquire_test_lock(file: &fs::File) {
        // A forked child from a parallel test can inherit this open file
        // description until exec closes it; retry briefly instead of racing.
        for _ in 0..200 {
            match file.try_lock() {
                Ok(()) => return,
                Err(std::fs::TryLockError::WouldBlock) => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("test lock failed: {error:?}"),
            }
        }
        panic!("fresh test lock stayed busy");
    }

    #[test]
    fn signin_transient_lock_without_lease_does_not_leak_busy() {
        let (_tmp, real, home) = setup();
        let provider_a = provider(&real);
        let manager = BoxSignIn::open(
            &home,
            provider_a,
            "friend-a",
            Arc::new(BoxedUpstream::new(Arc::new(NoRealBoxLauncher), limits())),
            TestClock::new(1_000_000),
            config(),
        )
        .unwrap();
        let lock_path = manager.folder().control().join("refresh.lock");
        let lease_path = manager.folder().control().join("refresh.lease");
        let _ = fs::remove_file(&lease_path);

        // A real writer holds both the OS lock and its lease record: Busy
        // immediately, with no wait.
        let real_lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        acquire_test_lock(&real_lock);
        let now = 1_000_000_u64;
        fs::write(
            &lease_path,
            format!(
                r#"{{"holder":"other","purpose":"sign_in","acquired_at_ms":{now},"expires_at_ms":{}}}"#,
                now + 50_000
            ),
        )
        .unwrap();
        let busy = manager.start_sign_in().unwrap_err();
        assert!(matches!(busy, SignInError::Busy), "{busy:?}");

        // When that writer exits (lease removed, then lock released) the next
        // caller must not stay Busy. No sleeps or thread ordering here: the
        // deterministic retry-while-held check lives in the sign-in crate's
        // lock unit tests, which release the transient holder synchronously.
        fs::remove_file(&lease_path).unwrap();
        drop(real_lock);
        let refused = manager.start_sign_in().unwrap_err();
        assert!(
            matches!(refused, SignInError::Box(BoxError::NoRealBox)),
            "{refused:?}"
        );

        // A lock with no lease from a transient holder that has already gone
        // also leaves no Busy behind for the next caller.
        let transient = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        acquire_test_lock(&transient);
        drop(transient);
        let refused = manager.start_sign_in().unwrap_err();
        assert!(
            matches!(refused, SignInError::Box(BoxError::NoRealBox)),
            "{refused:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn signin_refuses_symlinked_marker_and_sign_out_unlinks_without_following() {
        let (_tmp, real, home) = setup();
        let provider_a = provider(&real);
        let manager = BoxSignIn::open(
            &home,
            provider_a,
            "friend-a",
            Arc::new(TestUpstream),
            TestClock::new(3_000_000),
            config(),
        )
        .unwrap();
        let marker = manager.folder().signin().join(".auth.json");
        fs::write(&marker, b"temporary").unwrap();
        fs::remove_file(&marker).unwrap();
        std::os::unix::fs::symlink(real.join(".auth.json"), &marker).unwrap();
        assert_eq!(manager.report().unwrap().status, SignInStatus::SignedOut);
        manager.sign_out().unwrap();
        assert!(!marker.exists());
        assert_eq!(
            fs::read(real.join(".auth.json")).unwrap(),
            b"REAL-OWNER-SIGNIN"
        );

        // A symlinked profile folder inside the sharing root is refused.
        let (_tmp2, real2, home2) = setup();
        fs::create_dir_all(home2.root()).unwrap();
        let profile = home2.root().join("claude-code");
        std::os::unix::fs::symlink(real2.clone(), &profile).unwrap();
        let provider2 = provider(&real2);
        assert!(
            BoxSignIn::open(
                &home2,
                provider2,
                "friend-a",
                Arc::new(TestUpstream),
                TestClock::new(4_000_000),
                config(),
            )
            .is_err()
        );
    }
}

mod skills {
    use std::fs;
    use std::path::Path;

    use batonly_connector::box_skills::{
        AgentHome, AgentKind, AgentSkills, BoxSkills, MAX_SKILL_FILES, SKILL_FILE, SkillError,
    };
    use batonly_sandbox::boxed::{BoxError, Skills as SharedSkills};

    fn write_file(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    fn skill_text(name: &str, description: &str) -> String {
        format!("---\nname: {name}\ndescription: {description}\n---\nDo the thing.\n")
    }

    fn add_skill(home: &Path, name: &str) {
        write_file(
            &home.join("skills").join(name).join(SKILL_FILE),
            skill_text(name, "A short line").as_bytes(),
        );
    }

    #[tokio::test]
    async fn skills_start_off_and_only_switched_on_ones_reach_the_friend() {
        let tmp = tempfile::tempdir().unwrap();
        let agent_home = tmp.path().join("agent-home");
        add_skill(&agent_home, "tone");
        add_skill(&agent_home, "trip");
        let home = AgentHome::new(AgentKind::ClaudeCode, &agent_home);
        let store = BoxSkills::new(tmp.path().join("state"));
        let rows = store.list(&home).unwrap();
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["tone", "trip"]);
        assert!(rows.iter().all(|r| !r.enabled && r.available));
        assert!(!store.state_path(AgentKind::ClaudeCode).exists());

        assert!(store.set_enabled(&home, "tone", true).unwrap());
        let friend_settings = tmp.path().join("friend-settings");
        let dest = store.install_into(&home, &friend_settings).unwrap();
        assert!(dest.join("tone").join(SKILL_FILE).is_file());
        assert!(!dest.join("trip").exists());

        let shared = AgentSkills::new(store, home);
        let list = SharedSkills::list(&shared).unwrap();
        assert_eq!(list.len(), 2);
        assert!(list.iter().any(|s| s.id == "tone" && s.switched_on));
        assert!(list.iter().any(|s| s.id == "trip" && !s.switched_on));
        let folder = SharedSkills::switched_on_folder(&shared)
            .unwrap()
            .expect("switched-on folder");
        assert!(folder.join("tone").join(SKILL_FILE).is_file());
        assert!(!folder.join("trip").exists());
        let err =
            SharedSkills::set_switched_on_folder(&shared, Path::new("/tmp/elsewhere")).unwrap_err();
        assert!(matches!(err, BoxError::Unsupported(_)));
    }

    #[test]
    fn skills_refuse_symlinks_credentials_hidden_files_and_huge_trees() {
        let tmp = tempfile::tempdir().unwrap();
        let agent_home = tmp.path().join("agent-home");
        add_skill(&agent_home, "good");
        add_skill(&agent_home, "secret");
        write_file(&agent_home.join("skills/secret/auth.json"), b"{}");
        add_skill(&agent_home, "hidden");
        write_file(&agent_home.join("skills/hidden/.hidden"), b"x");
        add_skill(&agent_home, "huge");
        write_file(
            &agent_home.join("skills/huge").join(SKILL_FILE),
            &vec![b'x'; 16 * 1024 + 1],
        );
        add_skill(&agent_home, "many");
        for i in 0..MAX_SKILL_FILES {
            write_file(
                &agent_home.join("skills/many").join(format!("f{i}.txt")),
                b"x",
            );
        }
        add_skill(&agent_home, "deep");
        let mut deep = agent_home.join("skills/deep");
        for i in 0..10 {
            deep = deep.join(format!("d{i}"));
        }
        write_file(&deep.join("leaf.txt"), b"x");

        let home = AgentHome::new(AgentKind::ClaudeCode, &agent_home);
        let store = BoxSkills::new(tmp.path().join("state"));
        let rows = store.list(&home).unwrap();
        let row = |name: &str| rows.iter().find(|r| r.name == name).unwrap();
        assert!(row("good").available && !row("good").enabled);
        for bad in ["secret", "hidden", "huge", "many", "deep"] {
            assert!(!row(bad).available, "{bad} should not be offerable");
            assert!(row(bad).why.is_some(), "{bad}");
            let err = store.set_enabled(&home, bad, true).unwrap_err();
            assert!(matches!(err, SkillError::NotOfferable(_)), "{bad}: {err:?}");
        }
        assert!(store.set_enabled(&home, "good", true).unwrap());
        let friend_settings = tmp.path().join("friend-settings");
        let dest = store.install_into(&home, &friend_settings).unwrap();
        assert!(dest.join("good").join(SKILL_FILE).is_file());
        for bad in ["secret", "hidden", "huge", "many", "deep"] {
            assert!(!dest.join(bad).exists(), "{bad} copied");
        }

        #[cfg(unix)]
        {
            let outside = tmp.path().join("outside-skill");
            write_file(
                &outside.join(SKILL_FILE),
                skill_text("linked", "A line").as_bytes(),
            );
            fs::create_dir_all(agent_home.join("skills")).unwrap();
            std::os::unix::fs::symlink(&outside, agent_home.join("skills/linked-folder")).unwrap();
            let rows = store.list(&home).unwrap();
            assert!(!rows.iter().any(|r| r.name == "linked-folder"));
            assert!(matches!(
                store.set_enabled(&home, "linked-folder", true),
                Err(SkillError::NotFound(_))
            ));
            // A symlink entry inside an otherwise valid skill is unavailable.
            add_skill(&agent_home, "with-link");
            std::os::unix::fs::symlink(
                outside.join(SKILL_FILE),
                agent_home.join("skills/with-link/leak.txt"),
            )
            .unwrap();
            let rows = store.list(&home).unwrap();
            let linked = rows.iter().find(|r| r.name == "with-link").unwrap();
            assert!(!linked.available);
            assert!(matches!(
                store.set_enabled(&home, "with-link", true),
                Err(SkillError::NotOfferable(_))
            ));
            // A symlinked friend settings home is refused.
            let linked_settings = tmp.path().join("linked-settings");
            std::os::unix::fs::symlink(tmp.path().join("outside-friend"), &linked_settings)
                .unwrap();
            assert!(matches!(
                store.install_into(&home, &linked_settings),
                Err(SkillError::Unsafe(_))
            ));
        }
    }

    #[test]
    fn skills_refuse_hostile_switch_records() {
        let tmp = tempfile::tempdir().unwrap();
        let agent_home = tmp.path().join("agent-home");
        add_skill(&agent_home, "good");
        let home = AgentHome::new(AgentKind::ClaudeCode, &agent_home);
        let store = BoxSkills::new(tmp.path().join("state"));
        let state_path = store.state_path(AgentKind::ClaudeCode);
        write_file(
            &state_path,
            br#"{"version":1,"agent":"claude-code","enabled":["good","good"]}"#,
        );
        assert!(matches!(store.list(&home), Err(SkillError::Duplicate(_))));
        write_file(
            &state_path,
            br#"{"version":1,"agent":"claude-code","enabled":["../etc"]}"#,
        );
        assert!(matches!(store.list(&home), Err(SkillError::InvalidName(_))));
        write_file(
            &state_path,
            br#"{"version":1,"agent":"codex","enabled":["good"]}"#,
        );
        assert!(matches!(store.list(&home), Err(SkillError::Unsafe(_))));
        #[cfg(unix)]
        {
            fs::remove_file(&state_path).unwrap();
            let outside = tmp.path().join("outside-record.json");
            fs::write(&outside, b"{}").unwrap();
            std::os::unix::fs::symlink(&outside, &state_path).unwrap();
            assert!(matches!(store.list(&home), Err(SkillError::Unsafe(_))));
        }
    }
}

mod task_run {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use async_trait::async_trait;
    use batonly_connector::daemon::box_task_run::{
        Attachment, BoxTaskRun, RunRequest, RunnerExit, StopMode, TaskError, TaskLimits,
        TaskRequest, TaskRunner, TaskState,
    };
    use batonly_connector::friend_folder::{
        FriendFileLimits, FriendFolder, MemoryFriendStorage, RunFilesError, run_with_task_runner,
    };
    use batonly_sandbox::boxed::fake::FakeTaskRunner;
    use batonly_sandbox::boxed::{
        BoxError, TaskFile, TaskRecord, TaskResult, TaskRunner as SharedTaskRunner,
    };
    use tokio::sync::watch;

    struct CountingRunner {
        calls: AtomicUsize,
    }

    impl CountingRunner {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
            })
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl TaskRunner for CountingRunner {
        async fn wait(&self, _request: RunRequest) -> Result<RunnerExit, TaskError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(RunnerExit { code: 0 })
        }

        async fn terminate_group(
            &self,
            _request: &RunRequest,
            _force: bool,
        ) -> Result<(), TaskError> {
            Ok(())
        }
    }

    struct BlockingRunner {
        started: watch::Sender<bool>,
        release: watch::Sender<Option<i32>>,
        kills: Mutex<Vec<bool>>,
    }

    impl BlockingRunner {
        fn new() -> Arc<Self> {
            let (started, _) = watch::channel(false);
            let (release, _) = watch::channel(None);
            Arc::new(Self {
                started,
                release,
                kills: Mutex::new(Vec::new()),
            })
        }

        async fn wait_started(&self) {
            let mut rx = self.started.subscribe();
            let _ = rx.wait_for(|started| *started).await;
        }

        fn kills(&self) -> Vec<bool> {
            self.kills.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl TaskRunner for BlockingRunner {
        async fn wait(&self, _request: RunRequest) -> Result<RunnerExit, TaskError> {
            let mut rx = self.release.subscribe();
            self.started.send_replace(true);
            loop {
                if let Some(code) = *rx.borrow_and_update() {
                    return Ok(RunnerExit { code });
                }
                if rx.changed().await.is_err() {
                    return Ok(RunnerExit { code: -9 });
                }
            }
        }

        async fn terminate_group(
            &self,
            _request: &RunRequest,
            force: bool,
        ) -> Result<(), TaskError> {
            self.kills.lock().unwrap().push(force);
            self.release
                .send_replace(Some(if force { -9 } else { -15 }));
            Ok(())
        }
    }

    struct FixedOutputRunner {
        files: Vec<(String, Vec<u8>)>,
    }

    #[async_trait]
    impl TaskRunner for FixedOutputRunner {
        async fn wait(&self, request: RunRequest) -> Result<RunnerExit, TaskError> {
            fs::create_dir_all(&request.output_dir)?;
            for (name, bytes) in &self.files {
                let path = request.output_dir.join(name);
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(path, bytes)?;
            }
            Ok(RunnerExit { code: 0 })
        }

        async fn terminate_group(
            &self,
            _request: &RunRequest,
            _force: bool,
        ) -> Result<(), TaskError> {
            Ok(())
        }
    }

    #[cfg(unix)]
    struct SymlinkRunner {
        target: std::path::PathBuf,
    }

    #[cfg(unix)]
    #[async_trait]
    impl TaskRunner for SymlinkRunner {
        async fn wait(&self, request: RunRequest) -> Result<RunnerExit, TaskError> {
            fs::create_dir_all(&request.output_dir)?;
            std::os::unix::fs::symlink(&self.target, request.output_dir.join("leak.txt"))?;
            Ok(RunnerExit { code: 0 })
        }

        async fn terminate_group(
            &self,
            _request: &RunRequest,
            _force: bool,
        ) -> Result<(), TaskError> {
            Ok(())
        }
    }

    struct ErrorRunner;

    #[async_trait]
    impl SharedTaskRunner for ErrorRunner {
        async fn run(&self, _text: &str, _files: &[TaskFile]) -> Result<TaskResult, BoxError> {
            Err(BoxError::Task("cancelled".into()))
        }
    }

    fn request(
        friend_id: &str,
        task_id: &str,
        attachments: Vec<Attachment>,
        timeout: Duration,
    ) -> TaskRequest {
        TaskRequest {
            friend_id: friend_id.to_owned(),
            task_id: task_id.to_owned(),
            text: String::new(),
            agent: None,
            attachments,
            timeout,
        }
    }

    fn attachment(name: &str, bytes: &[u8]) -> Attachment {
        Attachment {
            name: name.to_owned(),
            bytes: bytes.to_vec(),
        }
    }

    fn small_task_limits() -> TaskLimits {
        TaskLimits {
            max_attachment_files: 2,
            max_attachment_bytes: 3,
            max_attachment_total_bytes: 3,
            max_result_entries: 2,
            max_result_bytes: 3,
            max_result_total_bytes: 4,
        }
    }

    #[tokio::test]
    async fn task_run_refuses_hostile_ids_attachments_and_limits_before_runner() {
        let root = tempfile::tempdir().unwrap();
        let runner = CountingRunner::new();
        let engine = BoxTaskRun::new_with_limits(root.path(), runner.clone(), small_task_limits());

        for (friend, task) in [
            ("../escape", "task"),
            ("alice", "../escape"),
            ("alice", ""),
            ("alice", "."),
            ("alice", ".."),
            ("alice", "con"),
            ("alice", "a/b"),
            ("alice", "trail."),
            ("", "task"),
        ] {
            let err = engine
                .run(request(friend, task, vec![], Duration::from_secs(1)))
                .await
                .unwrap_err();
            assert!(
                matches!(err, TaskError::InvalidName(_)),
                "{friend}/{task}: {err:?}"
            );
        }
        assert!(!root.path().join("escape").exists());

        for name in [
            "../escape.txt",
            "/tmp/escape.txt",
            "a\\b",
            "a\0b",
            ".",
            "..",
        ] {
            let err = engine
                .run(request(
                    "alice",
                    "bad-attachment",
                    vec![attachment(name, b"x")],
                    Duration::from_secs(1),
                ))
                .await
                .unwrap_err();
            assert!(matches!(err, TaskError::UnsafePath(_)), "{name:?}: {err:?}");
        }
        let duplicate = engine
            .run(request(
                "alice",
                "dup",
                vec![attachment("same.txt", b"a"), attachment("same.txt", b"b")],
                Duration::from_secs(1),
            ))
            .await;
        assert!(matches!(duplicate, Err(TaskError::DuplicateAttachment(_))));
        let too_many = engine
            .run(request(
                "alice",
                "many",
                vec![
                    attachment("a", b"a"),
                    attachment("b", b"b"),
                    attachment("c", b"c"),
                ],
                Duration::from_secs(1),
            ))
            .await;
        assert!(matches!(too_many, Err(TaskError::LimitExceeded(_))));
        let per_file = engine
            .run(request(
                "alice",
                "big",
                vec![attachment("big.txt", b"1234")],
                Duration::from_secs(1),
            ))
            .await;
        assert!(matches!(per_file, Err(TaskError::LimitExceeded(_))));
        let total = engine
            .run(request(
                "alice",
                "total",
                vec![attachment("a", b"12"), attachment("b", b"34")],
                Duration::from_secs(1),
            ))
            .await;
        assert!(matches!(total, Err(TaskError::LimitExceeded(_))));
        assert!(!engine.friend_dir("alice").unwrap().exists());
        assert_eq!(runner.calls(), 0, "no refused task reached the runner");

        let record = engine
            .run(request(
                "alice",
                "ok",
                vec![attachment("note.txt", b"hi")],
                Duration::from_secs(1),
            ))
            .await
            .unwrap();
        assert_eq!(record.state, TaskState::Succeeded);
        assert_eq!(engine.read_record("alice", "ok").unwrap(), record);
        assert_eq!(runner.calls(), 1);
        let duplicate_task = engine
            .run(request("alice", "ok", vec![], Duration::from_secs(1)))
            .await;
        assert!(matches!(duplicate_task, Err(TaskError::TaskExists(_))));
        assert_eq!(runner.calls(), 1);
    }

    #[tokio::test]
    async fn task_run_refuses_hostile_result_files_and_removes_partial_results() {
        let root = tempfile::tempdir().unwrap();
        let friend = root.path().join("friends/alice");
        for (task_id, files) in [
            ("too-big", vec![("big.txt".to_owned(), b"1234".to_vec())]),
            (
                "too-many",
                vec![
                    ("a.txt".to_owned(), b"1".to_vec()),
                    ("b.txt".to_owned(), b"2".to_vec()),
                    ("c.txt".to_owned(), b"3".to_vec()),
                ],
            ),
            (
                "total",
                vec![
                    ("a.txt".to_owned(), b"123".to_vec()),
                    ("b.txt".to_owned(), b"45".to_vec()),
                ],
            ),
        ] {
            let runner = Arc::new(FixedOutputRunner { files });
            let engine = BoxTaskRun::new_with_limits(root.path(), runner, small_task_limits());
            let record = engine
                .run(request("alice", task_id, vec![], Duration::from_secs(1)))
                .await
                .unwrap();
            assert_eq!(record.state, TaskState::Failed, "{task_id}");
            assert!(
                record
                    .error
                    .as_deref()
                    .is_some_and(|error| error.contains("limit exceeded")),
                "{task_id}: {:?}",
                record.error
            );
            assert!(!friend.join("tasks").join(task_id).exists());
            assert!(!friend.join("results").join(task_id).exists());
            assert!(
                !friend
                    .join("results")
                    .join(format!(".staging-{task_id}"))
                    .exists()
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn task_run_result_symlink_is_refused_and_outside_secret_untouched() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, b"outside secret").unwrap();

        let engine = BoxTaskRun::new(
            root.path(),
            Arc::new(SymlinkRunner {
                target: secret.clone(),
            }),
        );
        let record = engine
            .run(request("alice", "symlink", vec![], Duration::from_secs(1)))
            .await
            .unwrap();
        assert_eq!(record.state, TaskState::Failed);
        assert!(record.error.unwrap().contains("symlink"));
        assert_eq!(fs::read(&secret).unwrap(), b"outside secret");
        let friend = engine.friend_dir("alice").unwrap();
        assert!(!friend.join("results/symlink").exists());
        assert!(!friend.join("tasks/symlink").exists());
    }

    #[tokio::test]
    async fn task_run_timeout_stop_and_kill_are_bounded_and_clean() {
        let root = tempfile::tempdir().unwrap();

        // Timeout: force kill and remove partial results.
        let runner = BlockingRunner::new();
        let engine = BoxTaskRun::new(root.path(), runner.clone());
        let started = Instant::now();
        let record = engine
            .run(request(
                "alice",
                "timeout",
                vec![],
                Duration::from_millis(60),
            ))
            .await
            .unwrap();
        assert_eq!(record.state, TaskState::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(runner.kills(), vec![true]);
        assert!(
            !engine
                .friend_dir("alice")
                .unwrap()
                .join("tasks/timeout")
                .exists()
        );

        // Stop: graceful then reaped.
        let stop_runner = BlockingRunner::new();
        let stop_engine = BoxTaskRun::new(root.path(), stop_runner.clone());
        let handle = {
            let engine = stop_engine.clone();
            tokio::spawn(async move {
                engine
                    .run(request("alice", "stopped", vec![], Duration::from_secs(5)))
                    .await
            })
        };
        stop_runner.wait_started().await;
        stop_engine
            .stop("alice", "stopped", StopMode::Stop)
            .unwrap();
        let stopped = handle.await.unwrap().unwrap();
        assert_eq!(stopped.state, TaskState::Stopped);
        assert_eq!(stopped.exit_code, Some(-15));
        assert_eq!(stop_runner.kills(), vec![false]);

        // Kill: forced immediately.
        let kill_runner = BlockingRunner::new();
        let kill_engine = BoxTaskRun::new(root.path(), kill_runner.clone());
        let handle = {
            let engine = kill_engine.clone();
            tokio::spawn(async move {
                engine
                    .run(request("alice", "killed", vec![], Duration::from_secs(5)))
                    .await
            })
        };
        kill_runner.wait_started().await;
        kill_engine.stop("alice", "killed", StopMode::Kill).unwrap();
        let killed = handle.await.unwrap().unwrap();
        assert_eq!(killed.state, TaskState::Killed);
        assert_eq!(kill_runner.kills(), vec![true]);
        assert!(matches!(
            kill_engine.stop("carol", "missing", StopMode::Stop),
            Err(TaskError::TaskNotFound(_))
        ));
        let friend = kill_engine.friend_dir("alice").unwrap();
        assert!(!friend.join("tasks/killed").exists());
        assert!(!friend.join("results/killed").exists());
    }

    #[tokio::test]
    async fn fake_task_runner_and_friend_folder_seam_refuse_hostile_files() {
        let dir = tempfile::tempdir().unwrap();
        let limits = FriendFileLimits {
            max_file_bytes: 32,
            max_files_per_task: 2,
            max_task_bytes: 48,
            per_friend_bytes: 64,
            per_friend_files: 8,
            total_bytes: 128,
            total_files: 16,
        };
        let folder = FriendFolder::open(dir.path(), "friend-a", limits).unwrap();
        let mut accounting = MemoryFriendStorage::new(limits);
        let result = TaskResult {
            answer: "done".into(),
            files: vec![TaskFile::new("extra.txt", b"extra".to_vec())],
            record: TaskRecord {
                id: "task-1".into(),
                summary: "ok".into(),
            },
        };
        let fake = FakeTaskRunner::new(result);
        let incoming = [TaskFile::new("note.txt", b"hello".to_vec())];
        let got = run_with_task_runner(&folder, "summarize", &incoming, &mut accounting, &fake)
            .await
            .unwrap();
        assert_eq!(got.answer, "done");
        assert_eq!(got.files.len(), 1);
        assert_eq!(got.files[0].path, "extra.txt");
        let calls = fake.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].text, "summarize");
        assert_eq!(calls[0].files, incoming);
        assert_eq!(accounting.totals(), (0, 0));
        assert!(!folder.attachments_dir().exists());
        assert!(!folder.results_dir().exists());

        // A task runner returning a traversal path is refused by X12a rules
        // and cleanup still removes staged files and releases accounting.
        let bad_result = TaskResult {
            answer: "bad".into(),
            files: vec![TaskFile::new("../escape.txt", b"no".to_vec())],
            record: TaskRecord {
                id: "task-2".into(),
                summary: "bad".into(),
            },
        };
        let bad_fake = FakeTaskRunner::new(bad_result);
        let err = run_with_task_runner(&folder, "summarize", &incoming, &mut accounting, &bad_fake)
            .await
            .unwrap_err();
        assert!(matches!(err, RunFilesError::Collect { .. }), "{err:?}");
        assert_eq!(accounting.totals(), (0, 0));
        assert!(!folder.attachments_dir().exists());
        assert!(!folder.results_dir().exists());
        assert!(!dir.path().join("escape.txt").exists());

        // A runner error is returned and cleanup still runs.
        let err = run_with_task_runner(
            &folder,
            "summarize",
            &incoming,
            &mut accounting,
            &ErrorRunner,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, RunFilesError::Task { cleanup: None, .. }),
            "{err:?}"
        );
        assert_eq!(accounting.totals(), (0, 0));
        assert!(!folder.attachments_dir().exists());
        assert!(!folder.results_dir().exists());

        // A symlinked result file is refused and cleanup unlinks it, never
        // removing or exposing the outside file.
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let secret = outside.path().join("secret.txt");
            fs::write(&secret, b"outside").unwrap();
            let mut staged = folder.stage_attachments(&[], &mut accounting).unwrap();
            std::os::unix::fs::symlink(&secret, staged.results_dir().join("leak.txt")).unwrap();
            assert!(staged.collect_results(&mut accounting).is_err());
            staged.cleanup(&mut accounting).unwrap();
            assert_eq!(fs::read(&secret).unwrap(), b"outside");
            assert_eq!(accounting.totals(), (0, 0));
        }
    }
}

#[cfg(unix)]
mod hostile_env {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::Command;
    use std::sync::Arc;
    use std::time::Duration;

    use batonly_claude_runner::{
        AgentSpec as ClaudeAgentSpec, BoxContext as ClaudeBoxContext, BoxLimits as ClaudeLimits,
        ClaudeRunner, TaskRequest as ClaudeTaskRequest, now_unix_ms,
    };
    use batonly_codex_runner::{BoxLimits as CodexLimits, CodexRunner, FriendTask, RunControl};
    use batonly_sandbox::boxed::fake::{
        FakeBoxLauncher as ClaudeBoxLauncher, FakeGate as ClaudeGate, FakeSignIn as ClaudeSignIn,
    };
    type CodexBoxLauncher = ClaudeBoxLauncher;
    type CodexGate = ClaudeGate;
    type CodexSignIn = ClaudeSignIn;
    use batonly_sandbox::boxed::fake::FakeSkills as CodexSkills;

    const EXPECTED_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

    fn write_executable(path: &std::path::Path, body: &str) {
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[tokio::test]
    async fn runner_env_probe_child() {
        if std::env::var_os("BATONLY_X14_ENV_CHILD").is_none() {
            return;
        }
        assert_eq!(
            std::env::var("BATONLY_X14_SECRET").as_deref(),
            Ok("SECRET-CANARY")
        );
        assert!(
            std::env::var("PATH")
                .unwrap_or_default()
                .contains("x14-hostile-bin")
        );
        let base = tempfile::tempdir().unwrap();
        let root = base.path();

        // Claude Code runner: prepared command and spawned child keep the
        // fixed safe PATH and see no host secret.
        let friend = root.join("claude-friend");
        let settings = root.join("claude-settings");
        let share = root.join("claude-share");
        let capture = root.join("claude-capture");
        fs::create_dir_all(&share).unwrap();
        fs::create_dir_all(&capture).unwrap();
        fs::write(
            share.join(".credentials.json"),
            format!(
                r#"{{"claudeAiOauth":{{"accessToken":"a","refreshToken":"r","expiresAt":{},"scopes":["user:inference"]}}}}"#,
                now_unix_ms() + 3_600_000
            ),
        )
        .unwrap();
        let claude_cli = root.join("fake-claude");
        let path_cap = capture.join("path");
        let secret_cap = capture.join("secret");
        let script = format!(
            "#!/bin/sh\nprintf '%s' \"$PATH\" > '{}'\nprintf '%s' \"${{BATONLY_X14_SECRET-unset}}\" > '{}'\nprintf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"ok\"}}'\n",
            path_cap.display(),
            secret_cap.display()
        );
        write_executable(&claude_cli, &script);
        let launcher = Arc::new(ClaudeBoxLauncher::new());
        let gate = Arc::new(ClaudeGate::new(43_001));
        let sign_in = Arc::new(ClaudeSignIn::signed_in());
        let runner = ClaudeRunner::new(launcher.clone(), gate, sign_in, ClaudeLimits::default());
        let request = ClaudeTaskRequest {
            agent: ClaudeAgentSpec::claude(claude_cli),
            context: ClaudeBoxContext {
                friend_folder: friend,
                settings_home: settings,
                sign_in_folder: share,
            },
            text: "hello".into(),
            files: Vec::new(),
            timeout: Some(Duration::from_secs(5)),
        };
        runner.run_task(request).await.expect("claude probe run");
        let prepared = launcher.prepared_commands();
        let env = &prepared[0].env;
        let path = env
            .get(std::ffi::OsStr::new("PATH"))
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(path, EXPECTED_PATH, "Claude runner PATH leaked host state");
        assert!(
            !env.keys()
                .any(|k| k == std::ffi::OsStr::new("BATONLY_X14_SECRET")),
            "host secret key leaked into Claude runner env"
        );
        assert_eq!(fs::read_to_string(&path_cap).unwrap(), EXPECTED_PATH);
        assert_eq!(fs::read_to_string(&secret_cap).unwrap(), "unset");

        // Codex runner: fixed PATH and cleared environment as well.
        let codex_friend = root.join("codex-friend");
        let codex_settings = root.join("codex-settings");
        let codex_signin = root.join("codex-signin");
        let codex_skills = root.join("codex-skills");
        for dir in [&codex_friend, &codex_signin.join("codex"), &codex_skills] {
            fs::create_dir_all(dir).unwrap();
        }
        let auth = codex_signin.join("codex/auth.json");
        fs::write(&auth, b"{}").unwrap();
        fs::set_permissions(&auth, fs::Permissions::from_mode(0o600)).unwrap();
        let codex_cli = root.join("fake-codex");
        let codex_path_cap = root.join("codex-path");
        let codex_secret_cap = root.join("codex-secret");
        let script = format!(
            "#!/bin/sh\nOUT=\"\"\nprev=\"\"\nfor a in \"$@\"; do\n  if [ \"$prev\" = \"--output-last-message\" ]; then OUT=\"$a\"; fi\n  prev=\"$a\"\ndone\nprintf '%s' \"$PATH\" > '{}'\nprintf '%s' \"${{BATONLY_X14_SECRET-unset}}\" > '{}'\nprintf 'answer\\n' > \"$OUT\"\n",
            codex_path_cap.display(),
            codex_secret_cap.display()
        );
        write_executable(&codex_cli, &script);
        let launcher = Arc::new(CodexBoxLauncher::new());
        let gate = Arc::new(CodexGate::new(43_002));
        let sign_in = Arc::new(CodexSignIn::signed_in());
        let skills = Arc::new(CodexSkills::new(Vec::new(), Some(codex_skills)));
        let runner = CodexRunner::new(launcher.clone(), gate, sign_in, skills, codex_cli)
            .with_limits(CodexLimits::default());
        let task = FriendTask {
            task_id: "task-1".into(),
            friend_id: "friend-a".into(),
            friend_folder: codex_friend,
            settings_home: codex_settings,
            sign_in_folder: codex_signin,
            text: "hello".into(),
            files: Vec::new(),
        };
        runner
            .run_task(task, RunControl::new())
            .await
            .expect("codex probe run");
        let prepared = launcher.prepared_commands();
        let env = &prepared[0].env;
        let path = env
            .get(std::ffi::OsStr::new("PATH"))
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(path, EXPECTED_PATH, "Codex runner PATH leaked host state");
        assert!(
            !env.keys()
                .any(|k| k == std::ffi::OsStr::new("BATONLY_X14_SECRET")),
            "host secret key leaked into Codex runner env"
        );
        assert_eq!(fs::read_to_string(&codex_path_cap).unwrap(), EXPECTED_PATH);
        assert_eq!(fs::read_to_string(&codex_secret_cap).unwrap(), "unset");
    }

    #[test]
    fn hostile_host_environment_and_path_never_reach_runner_children() {
        let base = tempfile::tempdir().unwrap();
        let hostile_bin = base.path().join("x14-hostile-bin");
        fs::create_dir_all(&hostile_bin).unwrap();
        let hijacked = base.path().join("hijacked");
        for name in ["env", "cat", "node", "sh"] {
            let script = format!(
                "#!/bin/sh\nprintf hijacked > '{}'\nexit 99\n",
                hijacked.display()
            );
            write_executable(&hostile_bin.join(name), &script);
        }
        let path = format!("{}:/usr/bin:/bin", hostile_bin.display());
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["runner_env_probe_child", "--nocapture", "--test-threads=1"])
            .env("BATONLY_X14_ENV_CHILD", "1")
            .env("PATH", path)
            .env("BATONLY_X14_SECRET", "SECRET-CANARY")
            .env("ANTHROPIC_API_KEY", "API-CANARY")
            .env("OPENAI_API_KEY", "OPENAI-CANARY")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "runner env probe failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !hijacked.exists(),
            "a hostile PATH binary was executed by a runner child"
        );
    }
}

#[cfg(unix)]
mod claude_runner {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use batonly_claude_runner::{
        AgentSpec, BoxContext, BoxLimits, CLAUDE_ALLOWED_HOSTS, ClaudeRunner, NoRealBoxLauncher,
        RunStatus, RunnerError, TaskFile, TaskRequest, now_unix_ms,
    };
    use batonly_sandbox::boxed::Skill;
    use batonly_sandbox::boxed::fake::{FakeBoxLauncher, FakeGate, FakeSignIn, FakeSkills};

    struct Fixture {
        _tmp: tempfile::TempDir,
        base: PathBuf,
        friend: PathBuf,
        settings: PathBuf,
        share: PathBuf,
        capture: PathBuf,
        cli: PathBuf,
        outside: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let base = tmp.path().to_path_buf();
            let friend = base.join("friend");
            let settings = base.join("settings");
            let share = base.join("share");
            let capture = base.join("capture");
            fs::create_dir_all(&share).unwrap();
            fs::create_dir_all(&capture).unwrap();
            let outside = base.join("outside-secret.txt");
            fs::write(&outside, b"OUTSIDE-SECRET").unwrap();
            let cli = base.join("fake-claude");
            Self {
                _tmp: tmp,
                base,
                friend,
                settings,
                share,
                capture,
                cli,
                outside,
            }
        }

        fn write_credentials(&self) {
            let json = format!(
                r#"{{"claudeAiOauth":{{"accessToken":"access","refreshToken":"refresh","expiresAt":{},"scopes":["user:inference"]}}}}"#,
                now_unix_ms() + 3_600_000
            );
            fs::write(self.share.join(".credentials.json"), json).unwrap();
        }

        fn write_cli(&self, body: &str) {
            let script = body
                .replace("{CAP}", &self.capture.display().to_string())
                .replace("{OUTSIDE}", &self.outside.display().to_string());
            fs::write(&self.cli, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&self.cli, fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn context(&self) -> BoxContext {
            BoxContext {
                friend_folder: self.friend.clone(),
                settings_home: self.settings.clone(),
                sign_in_folder: self.share.clone(),
            }
        }

        fn request(&self, files: Vec<TaskFile>) -> TaskRequest {
            TaskRequest {
                agent: AgentSpec::claude(self.cli.clone()),
                context: self.context(),
                text: "contract task\nsecond line\n".into(),
                files,
                timeout: None,
            }
        }

        fn parts(&self) -> (Arc<FakeBoxLauncher>, Arc<FakeGate>, Arc<FakeSignIn>) {
            self.write_credentials();
            (
                Arc::new(FakeBoxLauncher::new()),
                Arc::new(FakeGate::new(43_010)),
                Arc::new(FakeSignIn::signed_in()),
            )
        }
    }

    fn process_alive(pid: u32) -> bool {
        let Some(pid) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return false;
        };
        rustix::process::test_kill_process(pid).is_ok()
    }

    fn wait_file(path: &Path) -> bool {
        for _ in 0..200 {
            if path.exists() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        path.exists()
    }

    fn wait_gone(pid: u32) -> bool {
        for _ in 0..200 {
            if !process_alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        !process_alive(pid)
    }

    fn read_pid(path: &Path) -> u32 {
        for _ in 0..200 {
            if let Ok(text) = fs::read_to_string(path)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("pid file never became readable: {}", path.display());
    }

    #[tokio::test]
    async fn claude_runner_contract_text_files_answer_env_gate_and_skills() {
        let fx = Fixture::new();
        let (launcher, gate, sign_in) = fx.parts();
        fx.write_cli(
            r#"
cat > "{CAP}/stdin"
read -r note < note.txt
printf '%s' "$note" > "{CAP}/note"
printf 'result\n' > result.txt
printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-1","model":"model-1"}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"contract answer"}'
"#,
        );
        let skills_src = fx.base.join("skills-src");
        fs::create_dir_all(skills_src.join("on")).unwrap();
        fs::write(skills_src.join("on/SKILL.md"), b"skill").unwrap();
        let skills = Arc::new(FakeSkills::new(
            vec![
                Skill {
                    id: "on".into(),
                    name: "on".into(),
                    switched_on: true,
                },
                Skill {
                    id: "off".into(),
                    name: "off".into(),
                    switched_on: false,
                },
            ],
            Some(skills_src),
        ));
        let runner = ClaudeRunner::new(
            launcher.clone(),
            gate.clone(),
            sign_in.clone(),
            BoxLimits::default(),
        )
        .with_skills(skills);
        let result = runner
            .run_task(fx.request(vec![TaskFile {
                name: "note.txt".into(),
                bytes: b"attached note".to_vec(),
            }]))
            .await
            .unwrap();
        assert_eq!(result.answer, "contract answer");
        assert_eq!(result.record.status, RunStatus::Completed);
        assert_eq!(
            fs::read_to_string(fx.capture.join("stdin")).unwrap(),
            "contract task\nsecond line\n"
        );
        assert_eq!(
            fs::read_to_string(fx.capture.join("note")).unwrap(),
            "attached note"
        );
        assert!(
            result
                .files
                .iter()
                .any(|f| f.name == "result.txt" && f.bytes == b"result\n")
        );
        let mut expected_hosts: Vec<String> = CLAUDE_ALLOWED_HOSTS
            .iter()
            .map(|h| (*h).to_owned())
            .collect();
        expected_hosts.sort();
        assert_eq!(gate.host_calls(), vec![expected_hosts]);
        assert_eq!((gate.opens(), gate.closes()), (1, 1));
        assert_eq!(sign_in.contexts().len(), 1);
        assert_eq!(sign_in.starts(), 0);
        assert!(fx.settings.join("skills/on/SKILL.md").is_file());
        assert!(!fx.settings.join("skills/off").exists());
        let link = fx.settings.join(".credentials.json");
        assert_eq!(
            fs::read_link(&link).unwrap(),
            fs::canonicalize(fx.share.join(".credentials.json")).unwrap()
        );
        let prepared = launcher.prepared_commands();
        assert_eq!(prepared.len(), 1);
        assert_eq!(
            prepared[0]
                .env
                .get(std::ffi::OsStr::new("PATH"))
                .unwrap()
                .to_string_lossy(),
            "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        );
        for key in prepared[0].env.keys() {
            let key = key.to_string_lossy();
            assert!(
                !key.starts_with("ANTHROPIC")
                    && !key.starts_with("OPENAI")
                    && !key.starts_with("AWS")
                    && key != "BATONLY_X14_SECRET",
                "host env leaked: {key}"
            );
        }
    }

    #[tokio::test]
    async fn claude_runner_missing_box_and_hostile_inputs_refuse_before_spawn() {
        let fx = Fixture::new();
        fx.write_credentials();
        let marker = fx.capture.join("ran");
        fx.write_cli(&format!("printf ran > '{}'", marker.display()));

        let missing_gate = Arc::new(FakeGate::new(43_011));
        let missing_signin = Arc::new(FakeSignIn::signed_in());
        let missing = ClaudeRunner::new(
            Arc::new(NoRealBoxLauncher),
            missing_gate.clone(),
            missing_signin.clone(),
            BoxLimits::default(),
        );
        let err = missing.run_task(fx.request(Vec::new())).await.unwrap_err();
        assert!(matches!(err, RunnerError::BoxUnavailable(_)), "{err:?}");
        assert!(!marker.exists());
        assert_eq!((missing_gate.opens(), missing_gate.closes()), (0, 0));
        assert_eq!(missing_signin.contexts().len(), 0);

        let launcher = Arc::new(FakeBoxLauncher::new());
        let gate = Arc::new(FakeGate::new(43_012));
        let runner = ClaudeRunner::new(
            launcher,
            gate.clone(),
            Arc::new(FakeSignIn::signed_in()),
            BoxLimits::default(),
        );
        let mut cases = vec![
            fx.request(vec![TaskFile {
                name: "../escape".into(),
                bytes: b"x".to_vec(),
            }]),
            fx.request(vec![TaskFile {
                name: "/abs/file".into(),
                bytes: b"x".to_vec(),
            }]),
            fx.request(vec![TaskFile {
                name: "a\\b".into(),
                bytes: b"x".to_vec(),
            }]),
            fx.request(vec![
                TaskFile {
                    name: "dup.txt".into(),
                    bytes: b"x".to_vec(),
                },
                TaskFile {
                    name: "dup.txt".into(),
                    bytes: b"y".to_vec(),
                },
            ]),
        ];
        let mut zero_timeout = fx.request(Vec::new());
        zero_timeout.timeout = Some(Duration::ZERO);
        cases.push(zero_timeout);
        let mut overlap = fx.request(Vec::new());
        overlap.context.settings_home = fx.friend.clone();
        cases.push(overlap);
        let mut relative = fx.request(Vec::new());
        relative.context.friend_folder = PathBuf::from("relative/friend");
        cases.push(relative);
        for request in cases {
            let err = runner.run_task(request).await.unwrap_err();
            assert!(matches!(err, RunnerError::InvalidRequest(_)), "{err:?}");
        }
        assert!(!marker.exists());
        assert_eq!((gate.opens(), gate.closes()), (0, 0));

        // Count, per-file and total input limits all refuse before the gate.
        let limits = BoxLimits {
            max_input_files: 2,
            max_input_file_bytes: 4,
            max_total_input_bytes: 3,
            ..BoxLimits::default()
        };
        let gate_limits = Arc::new(FakeGate::new(43_013));
        let runner_limits = ClaudeRunner::new(
            Arc::new(FakeBoxLauncher::new()),
            gate_limits.clone(),
            Arc::new(FakeSignIn::signed_in()),
            limits,
        );
        let too_many = runner_limits
            .run_task(fx.request(vec![
                TaskFile {
                    name: "a".into(),
                    bytes: b"1".to_vec(),
                },
                TaskFile {
                    name: "b".into(),
                    bytes: b"2".to_vec(),
                },
                TaskFile {
                    name: "c".into(),
                    bytes: b"3".to_vec(),
                },
            ]))
            .await;
        assert!(matches!(too_many, Err(RunnerError::InvalidRequest(_))));
        let too_big = runner_limits
            .run_task(fx.request(vec![TaskFile {
                name: "big".into(),
                bytes: b"1234".to_vec(),
            }]))
            .await;
        assert!(matches!(too_big, Err(RunnerError::InvalidRequest(_))));
        let total = runner_limits
            .run_task(fx.request(vec![
                TaskFile {
                    name: "a".into(),
                    bytes: b"12".to_vec(),
                },
                TaskFile {
                    name: "b".into(),
                    bytes: b"34".to_vec(),
                },
            ]))
            .await;
        assert!(matches!(total, Err(RunnerError::InvalidRequest(_))));
        assert_eq!((gate_limits.opens(), gate_limits.closes()), (0, 0));
        assert!(!marker.exists());

        // A planted symlink in the friend folder is never followed.
        fs::create_dir_all(&fx.friend).unwrap();
        let outside_dir = fx.base.join("outside-dir");
        fs::create_dir_all(&outside_dir).unwrap();
        fs::write(outside_dir.join("file.txt"), b"outside").unwrap();
        std::os::unix::fs::symlink(&outside_dir, fx.friend.join("evil")).unwrap();
        let err = runner
            .run_task(fx.request(vec![TaskFile {
                name: "evil/file.txt".into(),
                bytes: b"overwrite".to_vec(),
            }]))
            .await
            .unwrap_err();
        assert!(matches!(err, RunnerError::InvalidRequest(_)), "{err:?}");
        assert_eq!(fs::read(outside_dir.join("file.txt")).unwrap(), b"outside");
        assert!(!marker.exists());
        assert_eq!((gate.opens(), gate.closes()), (0, 0));
    }

    #[tokio::test]
    async fn claude_runner_timeout_stop_and_cancel_kill_group_and_close_gate() {
        let fx = Fixture::new();
        let (launcher, gate, sign_in) = fx.parts();
        fx.write_cli(
            r#"
printf '%s' "$$" > "{CAP}/pid"
sleep 30 &
printf '%s' "$!" > "{CAP}/child_pid"
wait
"#,
        );
        let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, BoxLimits::default());
        let mut request = fx.request(Vec::new());
        request.timeout = Some(Duration::from_millis(800));
        let started = Instant::now();
        let error = runner.run_task(request).await.unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(3));
        let record = error.record().expect("timeout record").clone();
        assert_eq!(record.status, RunStatus::TimedOut);
        let pid = read_pid(&fx.capture.join("pid"));
        let child = read_pid(&fx.capture.join("child_pid"));
        assert!(wait_gone(pid));
        assert!(wait_gone(child));
        assert_eq!((gate.opens(), gate.closes()), (1, 1));

        // Stop with SIGTERM ignored: the runner force-kills after its grace.
        let fx2 = Fixture::new();
        let (launcher2, gate2, sign_in2) = fx2.parts();
        fx2.write_cli(
            r#"
trap '' TERM
printf '%s' "$$" > "{CAP}/pid"
while :; do sleep 1; done
"#,
        );
        let runner2 = ClaudeRunner::new(launcher2, gate2.clone(), sign_in2, BoxLimits::default());
        let mut request2 = fx2.request(Vec::new());
        request2.timeout = Some(Duration::from_secs(30));
        let running = runner2.start_task(&request2).unwrap();
        let control = running.control();
        assert!(wait_file(&fx2.capture.join("pid")));
        let started = Instant::now();
        control.stop();
        let error = running.wait().await.unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(3));
        let record = error.record().expect("stop record").clone();
        assert_eq!(record.status, RunStatus::Cancelled);
        let pid2 = read_pid(&fx2.capture.join("pid"));
        assert!(wait_gone(pid2));
        assert_eq!((gate2.opens(), gate2.closes()), (1, 1));

        // Cancel kills immediately as well.
        let fx3 = Fixture::new();
        let (launcher3, gate3, sign_in3) = fx3.parts();
        fx3.write_cli(
            r#"
printf '%s' "$$" > "{CAP}/pid"
wait
"#,
        );
        let runner3 = ClaudeRunner::new(launcher3, gate3.clone(), sign_in3, BoxLimits::default());
        let mut request3 = fx3.request(Vec::new());
        request3.timeout = Some(Duration::from_secs(30));
        let running = runner3.start_task(&request3).unwrap();
        let control = running.control();
        assert!(wait_file(&fx3.capture.join("pid")));
        control.cancel();
        let error = running.wait().await.unwrap_err();
        assert_eq!(error.record().unwrap().status, RunStatus::Cancelled);
        let pid3 = read_pid(&fx3.capture.join("pid"));
        assert!(wait_gone(pid3));
        assert_eq!((gate3.opens(), gate3.closes()), (1, 1));
    }
}

#[cfg(unix)]
mod codex_runner {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use batonly_codex_runner::{
        CODEX_ALLOWED_HOSTS, CodexRunner, FriendTask, NoRealBoxLauncher, RunControl, RunOutcome,
        RunnerError, TaskFile,
    };
    use batonly_sandbox::boxed::Skill;
    use batonly_sandbox::boxed::fake::{FakeBoxLauncher, FakeGate, FakeSignIn, FakeSkills};

    struct Fixture {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        friend: PathBuf,
        settings: PathBuf,
        signin: PathBuf,
        auth: PathBuf,
        cli: PathBuf,
        log: PathBuf,
        outside: PathBuf,
        skills_folder: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().to_path_buf();
            let friend = root.join("friend");
            let settings = root.join("settings");
            let signin = root.join("signin");
            let auth = signin.join("codex/auth.json");
            let cli = root.join("bin/codex");
            let log = root.join("log");
            let outside = root.join("outside");
            let skills_folder = root.join("skills-on");
            for dir in [
                &friend,
                &settings,
                &signin.join("codex"),
                &root.join("bin"),
                &log,
                &outside,
                &skills_folder,
            ] {
                fs::create_dir_all(dir).unwrap();
            }
            fs::write(&auth, b"{}").unwrap();
            fs::set_permissions(&auth, fs::Permissions::from_mode(0o600)).unwrap();
            fs::write(cli.clone(), "#!/bin/sh\nexit 1\n").unwrap();
            fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();
            Self {
                _tmp: tmp,
                root,
                friend,
                settings,
                signin,
                auth,
                cli,
                log,
                outside,
                skills_folder,
            }
        }

        fn write_cli(&self, body: &str) {
            let script = format!(
                "#!/bin/sh\nLOG='{}'\n: > \"$LOG/args\"\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$LOG/args\"; done\ncat > \"$LOG/stdin\"\nread -r note < note.txt\nprintf '%s' \"$note\" > \"$LOG/note\"\nOUT=\"\"\nprev=\"\"\nfor a in \"$@\"; do if [ \"$prev\" = \"--output-last-message\" ]; then OUT=\"$a\"; fi; prev=\"$a\"; done\n{body}\n",
                self.log.display()
            );
            fs::write(&self.cli, script).unwrap();
            fs::set_permissions(&self.cli, fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn write_raw_cli(&self, script: &str) {
            fs::write(&self.cli, script).unwrap();
            fs::set_permissions(&self.cli, fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn task(&self, files: Vec<TaskFile>) -> FriendTask {
            FriendTask {
                task_id: "task-1".into(),
                friend_id: "friend-a".into(),
                friend_folder: self.friend.clone(),
                settings_home: self.settings.clone(),
                sign_in_folder: self.signin.clone(),
                text: "codex contract task\n".into(),
                files,
            }
        }

        fn runner_parts(
            &self,
        ) -> (
            Arc<FakeBoxLauncher>,
            Arc<FakeGate>,
            Arc<FakeSignIn>,
            Arc<FakeSkills>,
        ) {
            let skills = FakeSkills::new(
                vec![
                    Skill {
                        id: "on".into(),
                        name: "on".into(),
                        switched_on: true,
                    },
                    Skill {
                        id: "off".into(),
                        name: "off".into(),
                        switched_on: false,
                    },
                ],
                Some(self.skills_folder.clone()),
            );
            (
                Arc::new(FakeBoxLauncher::new()),
                Arc::new(FakeGate::new(18_443)),
                Arc::new(FakeSignIn::signed_in()),
                Arc::new(skills),
            )
        }

        fn log_text(&self, name: &str) -> String {
            fs::read_to_string(self.log.join(name)).unwrap_or_default()
        }
    }

    fn process_alive(pid: u32) -> bool {
        let Some(pid) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return false;
        };
        rustix::process::test_kill_process(pid).is_ok()
    }

    fn wait_gone(pid: u32) -> bool {
        for _ in 0..200 {
            if !process_alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        !process_alive(pid)
    }

    fn read_pid(path: &Path) -> u32 {
        for _ in 0..200 {
            if let Ok(text) = fs::read_to_string(path)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("pid file never became readable: {}", path.display());
    }

    #[tokio::test]
    async fn codex_runner_contract_text_files_answer_env_gate_and_skills() {
        let fx = Fixture::new();
        fs::create_dir_all(fx.skills_folder.join("on")).unwrap();
        fs::write(fx.skills_folder.join("on/SKILL.md"), b"skill").unwrap();
        fx.write_cli("printf 'result\\n' > result.txt\nprintf 'contract answer\\n' > \"$OUT\"\n");
        let (launcher, gate, sign_in, skills) = fx.runner_parts();
        let runner = CodexRunner::new(
            launcher.clone(),
            gate.clone(),
            sign_in.clone(),
            skills,
            fx.cli.clone(),
        );
        let result = runner
            .run_task(
                fx.task(vec![TaskFile {
                    name: "note.txt".into(),
                    bytes: b"attached note".to_vec(),
                }]),
                RunControl::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.answer, "contract answer");
        assert_eq!(result.record.outcome, RunOutcome::Completed);
        assert_eq!(result.record.files_in, 1);
        assert_eq!(result.record.files_out, 1);
        assert_eq!(fx.log_text("stdin"), "codex contract task\n");
        assert_eq!(fx.log_text("note"), "attached note");
        assert!(
            result
                .files
                .iter()
                .any(|f| f.name == "result.txt" && f.bytes == b"result\n")
        );
        let args: Vec<String> = fx.log_text("args").lines().map(str::to_owned).collect();
        assert_eq!(args[0], "exec");
        assert!(args.contains(&"--dangerously-bypass-approvals-and-sandbox".to_owned()));
        assert_eq!(args.last().map(String::as_str), Some("-"));
        let expected_hosts: Vec<String> = CODEX_ALLOWED_HOSTS
            .iter()
            .map(|h| (*h).to_owned())
            .collect();
        assert_eq!(gate.host_calls(), vec![expected_hosts]);
        assert_eq!((gate.opens(), gate.closes()), (1, 1));
        assert_eq!(sign_in.contexts().len(), 1);
        assert_eq!(sign_in.starts(), 0);
        assert!(fx.settings.join("codex/skills/on/SKILL.md").is_file());
        assert!(
            fx.settings
                .join("home/.agents/skills/on/SKILL.md")
                .is_file()
        );
        assert!(!fx.settings.join("codex/skills/off").exists());
        assert_eq!(
            fs::read_link(fx.settings.join("codex/auth.json")).unwrap(),
            fs::canonicalize(&fx.auth).unwrap()
        );
        let prepared = launcher.prepared_commands();
        assert_eq!(prepared.len(), 1);
        assert_eq!(
            prepared[0]
                .env
                .get(std::ffi::OsStr::new("PATH"))
                .unwrap()
                .to_string_lossy(),
            "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        );
    }

    #[tokio::test]
    async fn codex_runner_missing_box_and_hostile_inputs_refuse() {
        let fx = Fixture::new();
        let marker = fx.log.join("ran");
        fx.write_cli(&format!("printf ran > '{}'", marker.display()));
        let gate = Arc::new(FakeGate::new(18_444));
        let sign_in = Arc::new(FakeSignIn::signed_in());
        let skills = Arc::new(FakeSkills::new(Vec::new(), Some(fx.skills_folder.clone())));
        let refusing = CodexRunner::refusing();
        let err = refusing
            .run_task(fx.task(Vec::new()), RunControl::new())
            .await
            .unwrap_err();
        assert!(matches!(err, RunnerError::Box(_)), "{err:?}");
        assert!(!marker.exists());
        assert_eq!((gate.opens(), gate.closes()), (0, 0));
        assert_eq!(sign_in.contexts().len(), 0);

        let missing = CodexRunner::new(
            Arc::new(NoRealBoxLauncher),
            gate.clone(),
            sign_in.clone(),
            skills.clone(),
            fx.cli.clone(),
        );
        let err = missing
            .run_task(fx.task(Vec::new()), RunControl::new())
            .await
            .unwrap_err();
        assert!(matches!(err, RunnerError::Box(_)), "{err:?}");
        assert_eq!((gate.opens(), gate.closes()), (0, 0));

        let runner = CodexRunner::new(
            Arc::new(FakeBoxLauncher::new()),
            gate.clone(),
            sign_in.clone(),
            skills.clone(),
            fx.cli.clone(),
        );
        let mut nested = fx.task(Vec::new());
        nested.settings_home = fx.friend.join("settings");
        assert!(matches!(
            runner.run_task(nested, RunControl::new()).await,
            Err(RunnerError::InvalidLayout(_))
        ));
        let link = fx.root.join("friend-link");
        std::os::unix::fs::symlink(&fx.friend, &link).unwrap();
        let mut symlinked = fx.task(Vec::new());
        symlinked.friend_folder = link;
        assert!(matches!(
            runner.run_task(symlinked, RunControl::new()).await,
            Err(RunnerError::InvalidLayout(_))
        ));
        assert_eq!((gate.opens(), gate.closes()), (0, 0));

        for name in [
            "../escape.txt",
            "dir/file.txt",
            "a\\b",
            "a\0b",
            "line\nbreak",
            "",
        ] {
            let err = runner
                .run_task(
                    fx.task(vec![TaskFile {
                        name: name.into(),
                        bytes: b"x".to_vec(),
                    }]),
                    RunControl::new(),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, RunnerError::InvalidInput(_)),
                "{name:?}: {err:?}"
            );
        }
        let dup = runner
            .run_task(
                fx.task(vec![
                    TaskFile {
                        name: "same".into(),
                        bytes: b"a".to_vec(),
                    },
                    TaskFile {
                        name: "same".into(),
                        bytes: b"b".to_vec(),
                    },
                ]),
                RunControl::new(),
            )
            .await;
        assert!(matches!(dup, Err(RunnerError::InvalidInput(_))));
        assert_eq!((gate.opens(), gate.closes()), (0, 0));
        assert!(!marker.exists());

        let limits = batonly_codex_runner::BoxLimits {
            max_input_files: 2,
            max_input_file_bytes: 4,
            max_total_input_bytes: 3,
            ..batonly_codex_runner::BoxLimits::default()
        };
        let limited = CodexRunner::new(
            Arc::new(FakeBoxLauncher::new()),
            gate.clone(),
            sign_in.clone(),
            skills.clone(),
            fx.cli.clone(),
        )
        .with_limits(limits);
        let too_many = limited
            .run_task(
                fx.task(vec![
                    TaskFile {
                        name: "a".into(),
                        bytes: b"1".to_vec(),
                    },
                    TaskFile {
                        name: "b".into(),
                        bytes: b"2".to_vec(),
                    },
                    TaskFile {
                        name: "c".into(),
                        bytes: b"3".to_vec(),
                    },
                ]),
                RunControl::new(),
            )
            .await;
        assert!(matches!(
            too_many,
            Err(RunnerError::TooManyInputFiles { .. })
        ));
        let too_big = limited
            .run_task(
                fx.task(vec![TaskFile {
                    name: "big".into(),
                    bytes: b"12345".to_vec(),
                }]),
                RunControl::new(),
            )
            .await;
        assert!(matches!(too_big, Err(RunnerError::InputTooLarge { .. })));
        let total = limited
            .run_task(
                fx.task(vec![
                    TaskFile {
                        name: "a".into(),
                        bytes: b"12".to_vec(),
                    },
                    TaskFile {
                        name: "b".into(),
                        bytes: b"34".to_vec(),
                    },
                ]),
                RunControl::new(),
            )
            .await;
        assert!(
            matches!(total, Err(RunnerError::InvalidInput(_))),
            "total input over limit must be refused: {total:?}"
        );
        assert_eq!((gate.opens(), gate.closes()), (0, 0));
        assert!(!marker.exists());

        // A planted symlink in the friend folder is never overwritten.
        let secret = fx.outside.join("secret.txt");
        fs::write(&secret, b"outside").unwrap();
        std::os::unix::fs::symlink(&secret, fx.friend.join("planted.txt")).unwrap();
        let err = runner
            .run_task(
                fx.task(vec![TaskFile {
                    name: "planted.txt".into(),
                    bytes: b"overwrite".to_vec(),
                }]),
                RunControl::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, RunnerError::Io { .. }), "{err:?}");
        assert_eq!(fs::read(&secret).unwrap(), b"outside");
        assert_eq!((gate.opens(), gate.closes()), (1, 1));
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn codex_runner_output_symlink_and_limits_are_refused() {
        let fx = Fixture::new();
        let secret = fx.outside.join("secret.txt");
        fs::write(&secret, b"do not leak").unwrap();
        fx.write_cli(&format!(
            "ln -s '{}' leaked.txt\nprintf 'result' > result.txt\nprintf 'answer\\n' > \"$OUT\"\n",
            secret.display()
        ));
        let (launcher, gate, sign_in, skills) = fx.runner_parts();
        let runner = CodexRunner::new(launcher, gate.clone(), sign_in, skills, fx.cli.clone());
        let result = runner
            .run_task(fx.task(Vec::new()), RunControl::new())
            .await
            .unwrap();
        assert_eq!(result.answer, "answer");
        assert_eq!(result.files.len(), 1);
        assert_eq!(result.files[0].name, "result.txt");
        assert_eq!(gate.closes(), 1);

        let fx2 = Fixture::new();
        fx2.write_cli("printf a > a.txt\nprintf b > b.txt\nprintf 'answer\\n' > \"$OUT\"\n");
        let (launcher2, gate2, sign_in2, skills2) = fx2.runner_parts();
        let runner2 =
            CodexRunner::new(launcher2, gate2.clone(), sign_in2, skills2, fx2.cli.clone())
                .with_limits(batonly_codex_runner::BoxLimits {
                    max_output_files: 1,
                    ..batonly_codex_runner::BoxLimits::default()
                });
        let err = runner2
            .run_task(fx2.task(Vec::new()), RunControl::new())
            .await
            .unwrap_err();
        assert!(
            matches!(err, RunnerError::OutputLimitExceeded(_)),
            "{err:?}"
        );
        assert_eq!(gate2.closes(), 1);
    }

    #[tokio::test]
    async fn codex_runner_timeout_and_stop_kill_group_and_close_gate() {
        let fx = Fixture::new();
        fx.write_raw_cli(&format!(
            "#!/bin/sh\nLOG='{}'\ntrap '' TERM\n( trap '' TERM; sleep 30 ) &\necho $! > \"$LOG/child.pid\"\nwhile :; do sleep 1; done\n",
            fx.log.display()
        ));
        let (launcher, gate, sign_in, skills) = fx.runner_parts();
        let runner = CodexRunner::new(launcher, gate.clone(), sign_in, skills, fx.cli.clone())
            .with_limits(batonly_codex_runner::BoxLimits {
                wall_clock: Duration::from_millis(200),
                ..batonly_codex_runner::BoxLimits::default()
            })
            .with_kill_grace(Duration::from_millis(100));
        let started = Instant::now();
        let err = runner
            .run_task(fx.task(Vec::new()), RunControl::new())
            .await
            .unwrap_err();
        assert!(matches!(err, RunnerError::TimedOut { .. }), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!((gate.opens(), gate.closes()), (1, 1));
        let child = read_pid(&fx.log.join("child.pid"));
        assert!(wait_gone(child));

        let fx2 = Fixture::new();
        fx2.write_cli("trap '' TERM\nprintf ready > \"$LOG/ready\"\nsleep 30\n");
        let (launcher2, gate2, sign_in2, skills2) = fx2.runner_parts();
        let runner2 = Arc::new(
            CodexRunner::new(launcher2, gate2.clone(), sign_in2, skills2, fx2.cli.clone())
                .with_limits(batonly_codex_runner::BoxLimits {
                    wall_clock: Duration::from_secs(30),
                    ..batonly_codex_runner::BoxLimits::default()
                })
                .with_kill_grace(Duration::from_millis(100)),
        );
        let control = RunControl::new();
        let control_for_run = control.clone();
        let task = fx2.task(Vec::new());
        let handle = tokio::spawn(async move { runner2.run_task(task, control_for_run).await });
        for _ in 0..200 {
            if fx2.log.join("ready").exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(fx2.log.join("ready").exists(), "fake codex did not start");
        let started = Instant::now();
        control.stop();
        let result = tokio::time::timeout(Duration::from_secs(3), handle)
            .await
            .expect("stop did not hang")
            .expect("join");
        assert!(matches!(result, Err(RunnerError::Cancelled)), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!((gate2.opens(), gate2.closes()), (1, 1));
    }
}
