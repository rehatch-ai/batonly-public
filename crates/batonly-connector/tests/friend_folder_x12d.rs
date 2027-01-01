//! X12d: connector-side placement of friend attachments in the isolated
//! friend folder and collection of result files back out, with the box
//! task-runner fakes and a folder-reading test runner standing in for X5's
//! task run.
#![allow(clippy::needless_pass_by_value)]

use std::fs;
use std::path::PathBuf;

use async_trait::async_trait;
use batonly_connector::friend_folder::{
    FriendFileLimits, FriendFileRefusal, FriendFolder, FriendFolderError,
    FriendStorageAccounting as _, MemoryFriendStorage, RunFilesError, TaskFile,
    run_with_task_runner,
};
use batonly_sandbox::boxed::fake::FakeTaskRunner;
use batonly_sandbox::boxed::{BoxError, TaskRecord, TaskResult, TaskRunner};

fn limits() -> FriendFileLimits {
    FriendFileLimits {
        max_file_bytes: 32,
        max_files_per_task: 3,
        max_task_bytes: 48,
        per_friend_bytes: 64,
        per_friend_files: 8,
        total_bytes: 128,
        total_files: 16,
    }
}

fn write_result(folder: &FriendFolder, name: &str, bytes: &[u8]) {
    let results = folder.results_dir();
    fs::create_dir_all(&results).expect("results dir");
    fs::write(results.join(name), bytes).expect("result file");
}

fn record(summary: &str) -> TaskRecord {
    TaskRecord {
        id: "task-1".into(),
        summary: summary.into(),
    }
}

/// A fake task core that reads the staged attachments from the friend folder
/// and writes result files into its `results/` folder, as a folder-based
/// runner does.
struct FolderRunner {
    folder: PathBuf,
    cancel: bool,
}

#[async_trait]
impl TaskRunner for FolderRunner {
    async fn run(&self, text: &str, files: &[TaskFile]) -> Result<TaskResult, BoxError> {
        if text != "summarize" {
            return Err(BoxError::Task("unexpected text".into()));
        }
        for file in files {
            let placed = self.folder.join("attachments").join(&file.path);
            let got = fs::read(&placed).map_err(BoxError::Io)?;
            if got != file.bytes {
                return Err(BoxError::Task("attachment bytes differ".into()));
            }
        }
        let results = self.folder.join("results");
        if self.cancel {
            fs::create_dir_all(&results).map_err(BoxError::Io)?;
            fs::write(results.join("partial.txt"), b"partial").map_err(BoxError::Io)?;
            fs::write(self.folder.join("attachments").join("scratch.tmp"), b"junk")
                .map_err(BoxError::Io)?;
            return Err(BoxError::Task("cancelled".into()));
        }
        fs::write(results.join("summary.txt"), b"one row").map_err(BoxError::Io)?;
        fs::write(results.join("chart.bin"), [0xde, 0xad, 0xbe, 0xef]).map_err(BoxError::Io)?;
        Ok(TaskResult {
            answer: "finished".into(),
            files: Vec::new(),
            record: record("ok"),
        })
    }
}

#[test]
fn io_error_never_carries_the_host_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("hostfolder").join("missing");
    let error = FriendFolder::open(&missing, "friend-a", limits()).expect_err("missing folder");
    let shown = format!("{error} {error:?}");
    let host = dir.path().to_string_lossy();
    assert!(!shown.contains(host.as_ref()), "host path leaked: {shown}");
    assert!(!shown.contains("hostfolder"), "path leaked: {shown}");
    assert!(!shown.contains("missing"), "path leaked: {shown}");
    assert_eq!(error.code(), "file.failed");
}

#[test]
fn attachments_of_any_type_are_placed_opaque_and_non_executable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let folder = FriendFolder::open(dir.path(), "friend-a", limits()).expect("friend folder");
    let mut accounting = MemoryFriendStorage::new(limits());
    let incoming = [
        TaskFile::new("report.pdf", b"%PDF-1.7\x00\xff".to_vec()),
        TaskFile::new("payload.exe", b"MZ\x90\x00run me".to_vec()),
        TaskFile::new("empty", Vec::new()),
    ];
    let mut task = folder
        .stage_attachments(&incoming, &mut accounting)
        .expect("staged");
    assert_eq!(task.files().len(), 3);
    assert_eq!(task.files()[0].name, "report.pdf");
    assert_eq!(task.files()[0].media_type, "application/pdf");
    assert_eq!(task.files()[1].media_type, "application/octet-stream");
    assert_eq!(task.files()[2].size, 0);
    assert_eq!(accounting.usage("friend-a").friend_bytes, 20);
    assert_eq!(accounting.usage("friend-a").friend_files, 3);
    for (placed, input) in task.files().iter().zip(&incoming) {
        let path = task.attachments_dir().join(&placed.name);
        assert_eq!(fs::read(&path).expect("placed bytes"), input.bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode();
            assert_eq!(mode & 0o111, 0, "placed file {placed:?} is executable");
        }
    }
    task.cleanup(&mut accounting).expect("cleanup");
    assert_eq!(accounting.totals(), (0, 0));
    assert!(!folder.attachments_dir().exists());
    assert!(!folder.results_dir().exists());
}

#[test]
fn oversize_and_bad_names_are_refused_without_writing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let folder = FriendFolder::open(dir.path(), "friend-a", limits()).expect("friend folder");
    let mut accounting = MemoryFriendStorage::new(limits());

    let over = [TaskFile::new("big.bin", vec![0u8; 33])];
    assert!(matches!(
        folder.stage_attachments(&over, &mut accounting),
        Err(FriendFolderError::Refused(FriendFileRefusal::TooLarge))
    ));
    assert_eq!(accounting.totals(), (0, 0));
    assert!(!folder.attachments_dir().exists());

    for name in ["../escape", "a/b", "a\\b", "..", ".", "line\nbreak", ""] {
        let bad = [TaskFile::new(name, b"x".to_vec())];
        assert!(
            matches!(
                folder.stage_attachments(&bad, &mut accounting),
                Err(FriendFolderError::Refused(FriendFileRefusal::Name))
            ),
            "{name:?}"
        );
        assert_eq!(accounting.totals(), (0, 0));
        assert!(!folder.attachments_dir().exists());
    }
}

#[test]
fn task_count_total_and_duplicate_names_are_enforced() {
    let dir = tempfile::tempdir().expect("tempdir");
    let folder = FriendFolder::open(dir.path(), "friend-a", limits()).expect("friend folder");
    let mut accounting = MemoryFriendStorage::new(limits());

    let many: Vec<_> = (0..4)
        .map(|i| TaskFile::new(format!("f{i}.bin"), vec![1]))
        .collect();
    assert!(matches!(
        folder.stage_attachments(&many, &mut accounting),
        Err(FriendFolderError::Refused(FriendFileRefusal::TooMany))
    ));

    let heavy = [
        TaskFile::new("a.bin", vec![0u8; 25]),
        TaskFile::new("b.bin", vec![0u8; 25]),
    ];
    assert!(matches!(
        folder.stage_attachments(&heavy, &mut accounting),
        Err(FriendFolderError::Refused(FriendFileRefusal::TotalTooLarge))
    ));

    let twice = [
        TaskFile::new("same.bin", b"one".to_vec()),
        TaskFile::new("same.bin", b"two".to_vec()),
    ];
    assert!(matches!(
        folder.stage_attachments(&twice, &mut accounting),
        Err(FriendFolderError::DuplicateName(name)) if name == "same.bin"
    ));
    assert_eq!(accounting.totals(), (0, 0));
    assert!(!folder.attachments_dir().exists());
    assert!(!folder.results_dir().exists());
}

#[cfg(unix)]
#[test]
fn traversal_and_symlinks_never_leave_the_friend_folder() {
    use std::os::unix::fs::symlink;
    use std::path::Path;

    let dir = tempfile::tempdir().expect("tempdir");
    let friend = dir.path().join("friend");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&friend).expect("friend");
    fs::create_dir_all(&outside).expect("outside");
    let secret = outside.join("secret.txt");
    fs::write(&secret, b"outside-secret").expect("secret");
    let snapshot = |p: &Path| fs::read_dir(p).expect("outside list").count();
    let outside_before = snapshot(&outside);

    let folder = FriendFolder::open(&friend, "friend-a", limits()).expect("friend folder");
    let mut accounting = MemoryFriendStorage::new(limits());

    // A traversal name is refused and nothing appears outside.
    let escape = [TaskFile::new("../outside/evil.txt", b"bad".to_vec())];
    assert!(matches!(
        folder.stage_attachments(&escape, &mut accounting),
        Err(FriendFolderError::Refused(FriendFileRefusal::Name))
    ));
    assert!(!outside.join("evil.txt").exists());
    assert_eq!(snapshot(&outside), outside_before);

    // A link in place of the attachments folder is unlinked, not followed.
    symlink(&outside, folder.attachments_dir()).expect("attachments symlink");
    let good = [TaskFile::new("inside.txt", b"ok".to_vec())];
    let mut task = folder
        .stage_attachments(&good, &mut accounting)
        .expect("staged");
    assert!(task.attachments_dir().join("inside.txt").is_file());
    assert!(!outside.join("inside.txt").exists());
    task.cleanup(&mut accounting).expect("cleanup");
    assert_eq!(
        fs::read(&secret).expect("secret still readable"),
        b"outside-secret"
    );

    // A result symlink is refused and its target is untouched.
    let mut task = folder
        .stage_attachments(&[], &mut accounting)
        .expect("empty stage");
    symlink(&secret, task.results_dir().join("leak.txt")).expect("result symlink");
    assert!(matches!(
        task.collect_results(&mut accounting),
        Err(FriendFolderError::UnsafePath(_))
    ));
    assert_eq!(
        fs::read(&secret).expect("secret still readable"),
        b"outside-secret"
    );
    task.cleanup(&mut accounting)
        .expect("cleanup unlinks result link");
    assert_eq!(
        fs::read(&secret).expect("secret still readable"),
        b"outside-secret"
    );
    assert_eq!(snapshot(&outside), outside_before);

    // A link in place of the results folder itself is refused too.
    let mut task = folder
        .stage_attachments(&[], &mut accounting)
        .expect("empty stage");
    fs::remove_dir(task.results_dir()).expect("remove results dir");
    symlink(&outside, task.results_dir()).expect("results dir symlink");
    assert!(matches!(
        task.collect_results(&mut accounting),
        Err(FriendFolderError::UnsafePath(_))
    ));
    task.cleanup(&mut accounting).expect("cleanup");
    assert_eq!(
        fs::read(&secret).expect("secret still readable"),
        b"outside-secret"
    );
    assert_eq!(snapshot(&outside), outside_before);
    assert_eq!(accounting.totals(), (0, 0));
}

#[cfg(unix)]
#[test]
fn hard_linked_result_is_refused_and_not_removed_outside() {
    use std::fs::hard_link;

    let dir = tempfile::tempdir().expect("tempdir");
    let friend = dir.path().join("friend");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&friend).expect("friend");
    fs::create_dir_all(&outside).expect("outside");
    let secret = outside.join("secret.txt");
    fs::write(&secret, b"outside-secret").expect("secret");

    let folder = FriendFolder::open(&friend, "friend-a", limits()).expect("friend folder");
    let mut accounting = MemoryFriendStorage::new(limits());
    let mut task = folder
        .stage_attachments(&[], &mut accounting)
        .expect("empty stage");
    hard_link(&secret, task.results_dir().join("leak.txt")).expect("hard link");
    assert!(matches!(
        task.collect_results(&mut accounting),
        Err(FriendFolderError::UnsafePath(_))
    ));
    task.cleanup(&mut accounting).expect("cleanup");
    assert_eq!(
        fs::read(&secret).expect("secret still readable"),
        b"outside-secret"
    );
    assert_eq!(accounting.totals(), (0, 0));
}

#[test]
fn result_files_of_any_type_are_collected_removed_and_sorted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let folder = FriendFolder::open(dir.path(), "friend-a", limits()).expect("friend folder");
    let mut accounting = MemoryFriendStorage::new(limits());
    let mut task = folder
        .stage_attachments(&[], &mut accounting)
        .expect("empty stage");
    write_result(&folder, "z.bin", &[0xff, 0x00, 0x01]);
    write_result(&folder, "a.txt", b"hello");
    write_result(&folder, "empty", b"");

    let collected = task.collect_results(&mut accounting).expect("collected");
    let names: Vec<_> = collected.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(names, ["a.txt", "empty", "z.bin"]);
    assert_eq!(collected[0].bytes, b"hello");
    assert_eq!(collected[1].bytes, b"");
    assert_eq!(collected[2].bytes, [0xff, 0x00, 0x01]);
    assert!(!folder.results_dir().join("a.txt").exists());
    assert!(!folder.results_dir().join("z.bin").exists());
    assert_eq!(accounting.totals(), (0, 0));
    task.cleanup(&mut accounting).expect("cleanup");
    assert!(!folder.results_dir().exists());
}

#[test]
fn result_count_size_and_storage_limits_are_enforced() {
    let dir = tempfile::tempdir().expect("tempdir");
    let folder = FriendFolder::open(dir.path(), "friend-a", limits()).expect("friend folder");
    let mut accounting = MemoryFriendStorage::new(limits());

    // Too many result files.
    let mut task = folder
        .stage_attachments(&[], &mut accounting)
        .expect("empty stage");
    for i in 0..4 {
        write_result(&folder, &format!("r{i}.bin"), b"x");
    }
    assert!(matches!(
        task.collect_results(&mut accounting),
        Err(FriendFolderError::Refused(FriendFileRefusal::TooMany))
    ));
    task.cleanup(&mut accounting).expect("cleanup");

    // A result over the per-file cap.
    let mut task = folder
        .stage_attachments(&[], &mut accounting)
        .expect("empty stage");
    write_result(&folder, "big.bin", &[0u8; 33]);
    assert!(matches!(
        task.collect_results(&mut accounting),
        Err(FriendFolderError::Refused(FriendFileRefusal::TooLarge))
    ));
    task.cleanup(&mut accounting).expect("cleanup");

    // Two result files within the per-file cap but over the task total.
    let mut task = folder
        .stage_attachments(&[], &mut accounting)
        .expect("empty stage");
    write_result(&folder, "a.bin", &[0u8; 25]);
    write_result(&folder, "b.bin", &[0u8; 25]);
    assert!(matches!(
        task.collect_results(&mut accounting),
        Err(FriendFolderError::Refused(FriendFileRefusal::TotalTooLarge))
    ));
    task.cleanup(&mut accounting).expect("cleanup");

    // Per-friend and aggregate storage caps apply to result collection.
    let tight = FriendFileLimits {
        max_file_bytes: 10,
        max_files_per_task: 2,
        max_task_bytes: 20,
        per_friend_bytes: 8,
        per_friend_files: 4,
        total_bytes: 12,
        total_files: 4,
    };
    let folder = FriendFolder::open(dir.path(), "friend-a", tight).expect("friend folder");
    let mut accounting = MemoryFriendStorage::new(tight);
    let mut task = folder
        .stage_attachments(&[TaskFile::new("in.bin", vec![0u8; 6])], &mut accounting)
        .expect("staged");
    write_result(&folder, "out.bin", &[0u8; 3]);
    assert!(matches!(
        task.collect_results(&mut accounting),
        Err(FriendFolderError::Refused(
            FriendFileRefusal::PerFriendStorageFull
        ))
    ));
    assert!(folder.results_dir().join("out.bin").exists());
    task.cleanup(&mut accounting).expect("cleanup");
    assert_eq!(accounting.totals(), (0, 0));

    let mut task = folder
        .stage_attachments(&[TaskFile::new("in.bin", vec![0u8; 6])], &mut accounting)
        .expect("staged");
    accounting
        .reserve("friend-b", 6)
        .expect("aggregate has no room later");
    write_result(&folder, "out.bin", &[0u8; 1]);
    assert!(matches!(
        task.collect_results(&mut accounting),
        Err(FriendFolderError::Refused(
            FriendFileRefusal::AggregateStorageFull
        ))
    ));
    task.cleanup(&mut accounting).expect("cleanup");
    accounting.release("friend-b", 6);
    assert_eq!(accounting.totals(), (0, 0));
}

#[tokio::test]
async fn box_task_runner_fake_returns_checked_result_files_and_cleans_up() {
    let dir = tempfile::tempdir().expect("tempdir");
    let friend = dir.path().join("friend");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&friend).expect("friend");
    fs::create_dir_all(&outside).expect("outside");
    let sentinel = outside.join("sentinel.txt");
    fs::write(&sentinel, b"keep").expect("sentinel");

    let folder = FriendFolder::open(&friend, "friend-a", limits()).expect("friend folder");
    let mut accounting = MemoryFriendStorage::new(limits());
    let incoming = [
        TaskFile::new("input.csv", b"a,b\n1,2\n".to_vec()),
        TaskFile::new("shot.png", vec![0x89, b'P', b'N', b'G']),
    ];
    let runner = FakeTaskRunner::new(TaskResult {
        answer: "finished".into(),
        files: vec![TaskFile::new("summary.txt", b"one row".to_vec())],
        record: record("ok"),
    });
    let completed = run_with_task_runner(&folder, "summarize", &incoming, &mut accounting, &runner)
        .await
        .expect("completed");
    assert_eq!(completed.answer, "finished");
    assert_eq!(completed.files.len(), 1);
    assert_eq!(completed.files[0].path, "summary.txt");
    assert_eq!(completed.files[0].bytes, b"one row");
    let calls = runner.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].text, "summarize");
    assert_eq!(calls[0].files.as_slice(), incoming.as_slice());
    assert_eq!(accounting.totals(), (0, 0));
    assert!(!folder.attachments_dir().exists());
    assert!(!folder.results_dir().exists());
    assert_eq!(fs::read(&sentinel).expect("sentinel"), b"keep");
    assert_eq!(fs::read_dir(&outside).expect("outside").count(), 1);
    assert_eq!(fs::read_dir(&friend).expect("friend").count(), 0);
}

#[tokio::test]
async fn box_task_runner_fake_oversize_result_is_refused_and_cleaned() {
    let dir = tempfile::tempdir().expect("tempdir");
    let folder = FriendFolder::open(dir.path(), "friend-a", limits()).expect("friend folder");
    let mut accounting = MemoryFriendStorage::new(limits());
    let runner = FakeTaskRunner::new(TaskResult {
        answer: "too big".into(),
        files: vec![TaskFile::new("big.bin", vec![0u8; 33])],
        record: record("ok"),
    });
    let result = run_with_task_runner(
        &folder,
        "summarize",
        &[TaskFile::new("in.txt", b"input".to_vec())],
        &mut accounting,
        &runner,
    )
    .await;
    assert!(matches!(
        result,
        Err(RunFilesError::Collect {
            collect: FriendFolderError::Refused(FriendFileRefusal::TooLarge),
            cleanup: None
        })
    ));
    assert_eq!(accounting.totals(), (0, 0));
    assert!(!folder.attachments_dir().exists());
    assert!(!folder.results_dir().exists());
}

#[tokio::test]
async fn folder_runner_reads_attachments_and_results_are_collected_then_cleaned() {
    let dir = tempfile::tempdir().expect("tempdir");
    let friend = dir.path().join("friend");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&friend).expect("friend");
    fs::create_dir_all(&outside).expect("outside");
    let sentinel = outside.join("sentinel.txt");
    fs::write(&sentinel, b"keep").expect("sentinel");

    let folder = FriendFolder::open(&friend, "friend-a", limits()).expect("friend folder");
    let mut accounting = MemoryFriendStorage::new(limits());
    let incoming = [
        TaskFile::new("input.csv", b"a,b\n1,2\n".to_vec()),
        TaskFile::new("shot.png", vec![0x89, b'P', b'N', b'G']),
    ];
    let runner = FolderRunner {
        folder: folder.root().to_owned(),
        cancel: false,
    };
    let completed = run_with_task_runner(&folder, "summarize", &incoming, &mut accounting, &runner)
        .await
        .expect("completed");
    assert_eq!(completed.answer, "finished");
    let names: Vec<_> = completed.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(names, ["chart.bin", "summary.txt"]);
    assert_eq!(completed.files[0].bytes, [0xde, 0xad, 0xbe, 0xef]);
    assert_eq!(completed.files[1].bytes, b"one row");
    assert_eq!(accounting.totals(), (0, 0));
    assert!(!folder.attachments_dir().exists());
    assert!(!folder.results_dir().exists());
    assert_eq!(fs::read(&sentinel).expect("sentinel"), b"keep");
    assert_eq!(fs::read_dir(&outside).expect("outside").count(), 1);
    assert_eq!(fs::read_dir(&friend).expect("friend").count(), 0);
}

#[tokio::test]
async fn cancelled_task_cleans_partial_results_and_attachments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let friend = dir.path().join("friend");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&friend).expect("friend");
    fs::create_dir_all(&outside).expect("outside");
    let sentinel = outside.join("sentinel.txt");
    fs::write(&sentinel, b"keep").expect("sentinel");

    let folder = FriendFolder::open(&friend, "friend-a", limits()).expect("friend folder");
    let mut accounting = MemoryFriendStorage::new(limits());
    let incoming = [TaskFile::new("in.txt", b"input".to_vec())];
    let runner = FolderRunner {
        folder: folder.root().to_owned(),
        cancel: true,
    };
    let result =
        run_with_task_runner(&folder, "summarize", &incoming, &mut accounting, &runner).await;
    assert!(matches!(
        result,
        Err(RunFilesError::Task {
            task: BoxError::Task(message),
            cleanup: None
        }) if message == "cancelled"
    ));
    assert_eq!(accounting.totals(), (0, 0));
    assert!(!folder.attachments_dir().exists());
    assert!(!folder.results_dir().exists());
    assert_eq!(fs::read(&sentinel).expect("sentinel"), b"keep");
    assert_eq!(fs::read_dir(&outside).expect("outside").count(), 1);
    assert_eq!(fs::read_dir(&friend).expect("friend").count(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_and_cleanup_unlink_a_replaced_results_folder_without_touching_outside() {
    use std::os::unix::fs::symlink;

    struct ReplacingRunner {
        folder: PathBuf,
        outside: PathBuf,
    }
    #[async_trait]
    impl TaskRunner for ReplacingRunner {
        async fn run(&self, _text: &str, _files: &[TaskFile]) -> Result<TaskResult, BoxError> {
            let results = self.folder.join("results");
            fs::write(results.join("partial.txt"), b"partial").map_err(BoxError::Io)?;
            fs::remove_file(results.join("partial.txt")).map_err(BoxError::Io)?;
            fs::remove_dir(&results).map_err(BoxError::Io)?;
            symlink(&self.outside, &results).map_err(BoxError::Io)?;
            Err(BoxError::Task("cancelled".into()))
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let friend = dir.path().join("friend");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&friend).expect("friend");
    fs::create_dir_all(&outside).expect("outside");
    let secret = outside.join("secret.txt");
    fs::write(&secret, b"outside-secret").expect("secret");

    let folder = FriendFolder::open(&friend, "friend-a", limits()).expect("friend folder");
    let mut accounting = MemoryFriendStorage::new(limits());
    let runner = ReplacingRunner {
        folder: folder.root().to_owned(),
        outside: outside.clone(),
    };
    let result = run_with_task_runner(
        &folder,
        "summarize",
        &[TaskFile::new("in.txt", b"input".to_vec())],
        &mut accounting,
        &runner,
    )
    .await;
    assert!(matches!(result, Err(RunFilesError::Task { .. })));
    assert_eq!(accounting.totals(), (0, 0));
    assert_eq!(fs::read(&secret).expect("secret"), b"outside-secret");
    assert_eq!(fs::read_dir(&outside).expect("outside").count(), 1);
    assert!(!folder.attachments_dir().exists());
    assert!(!folder.results_dir().exists());
}
