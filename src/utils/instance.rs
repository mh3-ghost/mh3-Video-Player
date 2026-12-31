//! Windows single instance, cross-instance file forwarding, and keeping the
//! display awake while a video plays.

#[cfg(windows)]
mod imp {
    use std::ffi::OsStr;
    use std::io::{self, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, HANDLE};
    use windows_sys::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
    };
    use windows_sys::Win32::System::Threading::CreateMutexW;

    /// Ownership of the single-instance mutex; releasing it on drop lets the
    /// next launch become the running instance.
    pub struct InstanceGuard {
        handle: Option<HANDLE>,
    }

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            if let Some(handle) = self.handle {
                unsafe { CloseHandle(handle) };
            }
        }
    }

    fn wide(name: &str) -> Vec<u16> {
        OsStr::new(name).encode_wide().chain([0]).collect()
    }

    /// Become the running instance. `None` means another copy already holds
    /// the mutex and this launch should forward its files and exit.
    ///
    /// `MH3_VIDEO_PLAYER_INSTANCE` renames the mutex, which lets a second copy
    /// run on purpose and keeps tests independent of a running player.
    pub fn acquire() -> Option<InstanceGuard> {
        let name = std::env::var("MH3_VIDEO_PLAYER_INSTANCE")
            .unwrap_or_else(|_| "MH3VideoPlayer.SingleInstance".to_string());
        acquire_named(&name)
    }

    fn acquire_named(name: &str) -> Option<InstanceGuard> {
        let name = wide(&format!("Local\\{name}"));
        let handle = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
        if handle == 0 {
            // Without a mutex the launch cannot be de-duplicated, but refusing
            // to start is worse than one extra window.
            crate::utils::logger::warn("single instance mutex unavailable");
            return Some(InstanceGuard { handle: None });
        }
        if unsafe { windows_sys::Win32::Foundation::GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe { CloseHandle(handle) };
            return None;
        }
        Some(InstanceGuard {
            handle: Some(handle),
        })
    }

    /// Keep the display and the system awake while a video plays, and stop
    /// requesting it when playback pauses.
    pub fn keep_awake(on: bool) {
        let flags = if on {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        unsafe { SetThreadExecutionState(flags) };
    }

    /// Forward files and report whether a live instance picked them up. When
    /// nothing consumes the queue in time the caller starts normally instead
    /// of quitting against a stale mutex.
    pub fn hand_off(files: &[String]) -> bool {
        if files.is_empty() {
            return true;
        }
        let Ok(cwd) = std::env::current_dir() else {
            return false;
        };
        let files = forwarded_paths(files, &cwd);
        let Some(dir) = queue_dir() else {
            return false;
        };
        let request = match publish(&dir, &files) {
            Ok(request) => request,
            Err(error) => {
                crate::utils::logger::warn(&format!("forward to the running instance: {error}"));
                return false;
            }
        };
        // The running instance polls the queue about once a second.
        wait_for_handoff(&request, Duration::from_secs(2))
    }

    /// Relative arguments belong to the launching process's working folder.
    fn forwarded_paths(files: &[String], cwd: &Path) -> Vec<String> {
        files
            .iter()
            .map(|name| {
                let path = Path::new(name);
                if path.is_absolute() || crate::utils::format::is_remote_source(path) {
                    name.clone()
                } else {
                    cwd.join(path).to_string_lossy().into_owned()
                }
            })
            .collect()
    }

    const BATCH_HEADER: &[u8] = b"MH3-OPEN\0\x01";
    const RECEIPT_LIFETIME: Duration = Duration::from_secs(5 * 60);
    static NEXT_REQUEST: AtomicU64 = AtomicU64::new(0);

    #[derive(Debug)]
    struct ForwardRequest {
        ready: PathBuf,
    }

    impl ForwardRequest {
        fn state(&self, extension: &str) -> PathBuf {
            self.ready.with_extension(extension)
        }
    }

    fn request_id() -> String {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let sequence = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
        format!("open-{time:039}-{:010}-{sequence:020}", std::process::id())
    }

    fn encode_batch(files: &[String]) -> io::Result<Vec<u8>> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "file batch is too large");
        let count = u32::try_from(files.len()).map_err(|_| invalid())?;
        let mut body = Vec::from(BATCH_HEADER);
        body.extend_from_slice(&count.to_le_bytes());
        for name in files {
            let length = u32::try_from(name.len()).map_err(|_| invalid())?;
            body.extend_from_slice(&length.to_le_bytes());
            body.extend_from_slice(name.as_bytes());
        }
        Ok(body)
    }

    fn decode_batch(body: &[u8]) -> io::Result<Vec<PathBuf>> {
        fn invalid() -> io::Error {
            io::Error::new(io::ErrorKind::InvalidData, "incomplete file batch")
        }
        fn number(body: &mut &[u8]) -> io::Result<usize> {
            let bytes = body.get(..4).ok_or_else(invalid)?;
            let value = u32::from_le_bytes(bytes.try_into().unwrap()) as usize;
            *body = &body[4..];
            Ok(value)
        }
        let mut body = body.strip_prefix(BATCH_HEADER).ok_or_else(invalid)?;
        let count = number(&mut body)?;
        // Every entry needs at least its length; reject corrupt counts before
        // allocating or entering a potentially enormous loop.
        if count > body.len() / 4 {
            return Err(invalid());
        }
        let mut files = Vec::with_capacity(count);
        for _ in 0..count {
            let length = number(&mut body)?;
            let name = body.get(..length).ok_or_else(invalid)?;
            let name = std::str::from_utf8(name).map_err(|_| invalid())?;
            files.push(PathBuf::from(name));
            body = &body[length..];
        }
        if !body.is_empty() {
            return Err(invalid());
        }
        Ok(files)
    }

    fn publish(dir: &Path, files: &[String]) -> io::Result<ForwardRequest> {
        std::fs::create_dir_all(dir)?;
        let request = ForwardRequest {
            ready: dir.join(request_id()).with_extension("ready"),
        };
        let writing = request.state("writing");
        let result = (|| {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&writing)?;
            file.write_all(&encode_batch(files)?)?;
            file.sync_all()?;
            drop(file);
            // Only a closed, complete batch becomes visible to the receiver.
            std::fs::rename(&writing, &request.ready)
        })();
        if let Err(error) = result {
            let _ = std::fs::remove_file(&writing);
            return Err(error);
        }
        Ok(request)
    }

    fn wait_for_handoff(request: &ForwardRequest, timeout: Duration) -> bool {
        let started = Instant::now();
        loop {
            let accepted = request.state("accepted");
            if accepted.exists() {
                let _ = std::fs::remove_file(accepted);
                return true;
            }
            let Some(remaining) = timeout.checked_sub(started.elapsed()) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(100)));
        }

        // Serialize cancellation with delivery. Competing Windows rename calls
        // can already hold handles to the same file, so a rename alone must not
        // decide two different delivery owners.
        let Some(dir) = request.ready.parent() else {
            return true;
        };
        let Ok(_queue_lock) = lock_queue(dir) else {
            // Keep the published request pending when the receiver is busy.
            // Only confirmed cancellation permits a local fallback.
            return true;
        };
        // A timeout may retract only this launch's still-unclaimed batch.
        let cancelled = request.state("cancelled");
        if std::fs::rename(&request.ready, &cancelled).is_ok() {
            let _ = std::fs::remove_file(cancelled);
            return false;
        }
        // Check in state-transition order: a receiver can move the file
        // between these observations, but cannot move it behind our checks.
        // A claimed batch remains on disk until accepted and is retried even
        // after a receiver restart. Starting another window would duplicate it.
        if request.ready.exists() || request.state("claimed").exists() {
            return true;
        }
        let accepted = request.state("accepted");
        if accepted.exists() {
            let _ = std::fs::remove_file(accepted);
            return true;
        }
        // A receipt may already have aged out after a suspended sender wakes.
        // Once publication succeeds, only a successful cancellation permits
        // local fallback; every other state still belongs to the receiver.
        true
    }

    /// Paths queued by a second launch, oldest first.
    pub fn take_forwarded() -> Vec<PathBuf> {
        let Some(dir) = queue_dir() else {
            return Vec::new();
        };
        take_forwarded_from(&dir)
    }

    /// An open handle denies every other opener until dropped. The empty lock
    /// file can stay on disk: process exit releases the handle after a crash.
    fn lock_queue(dir: &Path) -> io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(dir.join("handoff.lock"))
    }

    fn take_forwarded_from(dir: &Path) -> Vec<PathBuf> {
        let Ok(_queue_lock) = lock_queue(dir) else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut queued = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            match path.extension().and_then(OsStr::to_str) {
                Some("ready" | "claimed") => queued.push(path),
                Some("accepted") => {
                    // A sender normally removes its receipt. Clean up the
                    // receipts of senders that exited before observing it.
                    let age = entry
                        .metadata()
                        .and_then(|metadata| metadata.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok());
                    if age.is_some_and(|age| age > RECEIPT_LIFETIME) {
                        let _ = std::fs::remove_file(path);
                    }
                }
                _ => {}
            }
        }
        queued.sort_unstable();
        let mut files = Vec::new();
        for path in queued {
            let request = ForwardRequest {
                ready: path.with_extension("ready"),
            };
            let claimed = request.state("claimed");
            if path == request.ready && std::fs::rename(&path, &claimed).is_err() {
                continue;
            }
            // Failed reads retain the claimed batch for a later poll instead
            // of acknowledging and silently losing it.
            let batch = match std::fs::read(&claimed).and_then(|body| decode_batch(&body)) {
                Ok(batch) => batch,
                Err(error) => {
                    crate::utils::logger::warn(&format!("read forwarded file batch: {error}"));
                    continue;
                }
            };
            let start = files.len();
            files.extend(batch);
            // The immutable payload becomes this request's receipt only once
            // its complete batch has been loaded for delivery to the UI.
            if std::fs::rename(&claimed, request.state("accepted")).is_err() {
                files.truncate(start);
            }
        }
        files
    }

    fn queue_dir() -> Option<PathBuf> {
        let base = std::env::var_os("MH3_VIDEO_PLAYER_QUEUE")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("LOCALAPPDATA")
                    .map(|base| PathBuf::from(base).join("MH3VideoPlayer"))
            })?;
        Some(base.join("requests"))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::{Arc, Barrier};

        struct TestQueue(PathBuf);

        impl TestQueue {
            fn new() -> Self {
                let path = std::env::temp_dir().join(format!("mh3-queue-{}", request_id()));
                std::fs::create_dir(&path).unwrap();
                Self(path)
            }
        }

        impl Drop for TestQueue {
            fn drop(&mut self) {
                let temp = std::env::temp_dir();
                // Only remove the unique temporary directory created above.
                if self.0.parent() == Some(temp.as_path())
                    && self
                        .0
                        .file_name()
                        .and_then(OsStr::to_str)
                        .is_some_and(|name| name.starts_with("mh3-queue-open-"))
                {
                    let _ = std::fs::remove_dir_all(&self.0);
                }
            }
        }

        #[test]
        fn forwarded_relative_paths_use_the_senders_working_directory() {
            let cwd = Path::new(r"C:\Sender\Videos");
            let paths = forwarded_paths(
                &["clip.mp4".to_string(), r"..\other\café.mkv".to_string()],
                cwd,
            );
            assert_eq!(
                paths,
                [
                    cwd.join("clip.mp4").to_string_lossy().into_owned(),
                    cwd.join(r"..\other\café.mkv")
                        .to_string_lossy()
                        .into_owned(),
                ]
            );
            assert!(paths.iter().all(|path| Path::new(path).is_absolute()));
        }

        #[test]
        fn forwarded_absolute_paths_and_remote_urls_are_preserved() {
            let files = [
                r"D:\Videos\clip.mp4",
                r"\\server\share\clip.mp4",
                "https://example.org/clip.mp4?token=a%20b",
                "RTSP://camera/live",
            ]
            .map(str::to_string);
            assert_eq!(forwarded_paths(&files, Path::new(r"C:\Sender")), files);
        }

        #[test]
        fn second_acquire_sees_the_first_instance() {
            let name = format!("mh3-test-{}", std::process::id());
            let first = acquire_named(&name);
            assert!(first.is_some(), "the first acquire must win the mutex");
            assert!(
                acquire_named(&name).is_none(),
                "a second acquire must see the running instance"
            );
            drop(first);
            assert!(
                acquire_named(&name).is_some(),
                "releasing the guard frees the slot"
            );
        }

        #[test]
        fn forwarded_files_are_queued_and_taken_once() {
            let dir = TestQueue::new();
            let request =
                publish(&dir.0, &["a.mp4".to_string(), "b.mkv".to_string()]).expect("queue file");
            let taken = take_forwarded_from(&dir.0);
            assert_eq!(
                taken,
                [PathBuf::from("a.mp4"), PathBuf::from("b.mkv")].to_vec()
            );
            assert!(
                take_forwarded_from(&dir.0).is_empty(),
                "the queue is consumed once"
            );
            assert!(wait_for_handoff(&request, Duration::ZERO));
            assert!(!request.state("accepted").exists());
        }

        #[test]
        fn concurrent_launches_deliver_complete_batches_without_losing_files() {
            const SENDERS: usize = 24;
            let dir = TestQueue::new();
            let start = Arc::new(Barrier::new(SENDERS + 1));
            let mut senders = Vec::new();
            for index in 0..SENDERS {
                let queue = dir.0.clone();
                let start = start.clone();
                senders.push(std::thread::spawn(move || {
                    start.wait();
                    publish(
                        &queue,
                        &[
                            format!("{index:02}-first.mp4"),
                            format!("{index:02}-second.mkv"),
                        ],
                    )
                    .unwrap()
                }));
            }
            start.wait();
            let started = Instant::now();
            let mut taken = Vec::new();
            while taken.len() < SENDERS * 2 && started.elapsed() < Duration::from_secs(10) {
                taken.extend(take_forwarded_from(&dir.0));
                std::thread::sleep(Duration::from_millis(1));
            }
            let requests: Vec<_> = senders
                .into_iter()
                .map(|sender| sender.join().unwrap())
                .collect();
            taken.extend(take_forwarded_from(&dir.0));
            assert_eq!(
                taken.len(),
                SENDERS * 2,
                "every launch arrives exactly once"
            );
            let mut batches = std::collections::BTreeSet::new();
            for pair in taken.as_chunks::<2>().0 {
                let first = pair[0].to_str().unwrap();
                let index = first.strip_suffix("-first.mp4").unwrap();
                assert_eq!(pair[1], PathBuf::from(format!("{index}-second.mkv")));
                assert!(batches.insert(index.to_string()), "a launch was duplicated");
            }
            assert_eq!(batches.len(), SENDERS);
            for request in requests {
                assert!(wait_for_handoff(&request, Duration::ZERO));
            }
            assert!(take_forwarded_from(&dir.0).is_empty());
        }

        #[test]
        fn incomplete_publication_is_hidden_until_the_whole_batch_is_ready() {
            let dir = TestQueue::new();
            let request = ForwardRequest {
                ready: dir.0.join(request_id()).with_extension("ready"),
            };
            let names = ["first.mp4".to_string(), "زیرنویس café.mkv".to_string()];
            let body = encode_batch(&names).unwrap();
            let split = body.len() / 2;
            std::fs::write(request.state("writing"), &body[..split]).unwrap();
            assert!(take_forwarded_from(&dir.0).is_empty());
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(request.state("writing"))
                .unwrap();
            file.write_all(&body[split..]).unwrap();
            drop(file);
            std::fs::rename(request.state("writing"), &request.ready).unwrap();
            assert_eq!(
                take_forwarded_from(&dir.0),
                names.iter().map(PathBuf::from).collect::<Vec<_>>()
            );
            assert!(wait_for_handoff(&request, Duration::ZERO));
        }

        #[test]
        fn timeout_retracts_only_its_own_unclaimed_batch() {
            let dir = TestQueue::new();
            let first = publish(&dir.0, &["first.mp4".to_string()]).unwrap();
            let second = publish(&dir.0, &["second.mkv".to_string()]).unwrap();
            assert!(!wait_for_handoff(&first, Duration::ZERO));
            assert_eq!(take_forwarded_from(&dir.0), [PathBuf::from("second.mkv")]);
            assert!(wait_for_handoff(&second, Duration::ZERO));
        }

        #[test]
        fn another_launch_receipt_cannot_acknowledge_an_unclaimed_batch() {
            let dir = TestQueue::new();
            let first = publish(&dir.0, &["first.mp4".to_string()]).unwrap();
            assert_eq!(take_forwarded_from(&dir.0), [PathBuf::from("first.mp4")]);
            let second = publish(&dir.0, &["second.mkv".to_string()]).unwrap();
            assert!(!wait_for_handoff(&second, Duration::ZERO));
            assert!(wait_for_handoff(&first, Duration::ZERO));
            assert!(take_forwarded_from(&dir.0).is_empty());
        }

        #[test]
        fn timeout_after_receiver_claim_does_not_duplicate_local_fallback() {
            let dir = TestQueue::new();
            let request = publish(&dir.0, &["claimed.mp4".to_string()]).unwrap();
            std::fs::rename(&request.ready, request.state("claimed")).unwrap();
            assert!(wait_for_handoff(&request, Duration::ZERO));
            assert!(request.state("claimed").exists());
            // A later receiver poll also recovers a claim left by a restart.
            assert_eq!(take_forwarded_from(&dir.0), [PathBuf::from("claimed.mp4")]);
            assert!(take_forwarded_from(&dir.0).is_empty());
        }

        #[test]
        fn concurrent_receivers_deliver_each_request_only_once() {
            const REQUESTS: usize = 32;
            const RECEIVERS: usize = 8;
            let dir = TestQueue::new();
            let requests: Vec<_> = (0..REQUESTS)
                .map(|index| publish(&dir.0, &[format!("{index:02}.mp4")]).unwrap())
                .collect();
            let start = Arc::new(Barrier::new(RECEIVERS));
            let receivers: Vec<_> = (0..RECEIVERS)
                .map(|_| {
                    let queue = dir.0.clone();
                    let start = start.clone();
                    std::thread::spawn(move || {
                        start.wait();
                        take_forwarded_from(&queue)
                    })
                })
                .collect();
            let mut taken: Vec<_> = receivers
                .into_iter()
                .flat_map(|receiver| receiver.join().unwrap())
                .collect();
            taken.extend(take_forwarded_from(&dir.0));
            taken.sort_unstable();
            assert_eq!(
                taken,
                (0..REQUESTS)
                    .map(|index| PathBuf::from(format!("{index:02}.mp4")))
                    .collect::<Vec<_>>()
            );
            for request in requests {
                assert!(wait_for_handoff(&request, Duration::ZERO));
            }
        }

        #[test]
        fn cancellation_racing_a_claim_has_exactly_one_delivery_owner() {
            let dir = TestQueue::new();
            // Both processes contend for the same ready file. Regardless of
            // who wins, local fallback and receiver delivery must be exclusive.
            for index in 0..64 {
                let name = format!("{index}.mp4");
                let request = publish(&dir.0, std::slice::from_ref(&name)).unwrap();
                let start = Arc::new(Barrier::new(2));
                let receiver_start = start.clone();
                let queue = dir.0.clone();
                let receiver = std::thread::spawn(move || {
                    receiver_start.wait();
                    take_forwarded_from(&queue)
                });
                start.wait();
                let handed_off = wait_for_handoff(&request, Duration::ZERO);
                let mut taken = receiver.join().unwrap();
                // A failed receiver claim can be retried by the next poll.
                taken.extend(take_forwarded_from(&dir.0));
                if handed_off {
                    assert_eq!(taken, [PathBuf::from(name)]);
                } else {
                    assert!(taken.is_empty(), "a cancelled request was delivered");
                }
                assert!(!request.ready.exists());
                assert!(!request.state("claimed").exists());
            }
        }

        #[test]
        fn corrupt_batch_is_retained_without_partial_delivery_or_receipt() {
            let dir = TestQueue::new();
            let request =
                publish(&dir.0, &["first.mp4".to_string(), "second.mkv".to_string()]).unwrap();
            let body = std::fs::read(&request.ready).unwrap();
            std::fs::write(&request.ready, &body[..body.len() - 1]).unwrap();
            assert!(take_forwarded_from(&dir.0).is_empty());
            assert!(request.state("claimed").exists());
            assert!(!request.state("accepted").exists());
            std::fs::write(request.state("claimed"), body).unwrap();
            assert_eq!(
                take_forwarded_from(&dir.0),
                [PathBuf::from("first.mp4"), PathBuf::from("second.mkv")]
            );
            assert!(wait_for_handoff(&request, Duration::ZERO));
        }

        #[test]
        fn batch_encoding_preserves_exact_paths_and_rejects_trailing_data() {
            let names = [
                "  leading spaces.mp4".to_string(),
                "https://example.org/clip.mp4?title=سلام%20café".to_string(),
            ];
            let mut body = encode_batch(&names).unwrap();
            assert_eq!(
                decode_batch(&body).unwrap(),
                names.iter().map(PathBuf::from).collect::<Vec<_>>()
            );
            body.push(0);
            assert!(decode_batch(&body).is_err());
        }
    }
}

#[cfg(windows)]
pub use imp::*;

#[cfg(not(windows))]
mod imp {
    /// Non-Windows builds have no single-instance guard.
    pub struct InstanceGuard;

    pub fn acquire() -> Option<InstanceGuard> {
        Some(InstanceGuard)
    }

    pub fn keep_awake(_on: bool) {}

    pub fn hand_off(_files: &[String]) -> bool {
        true
    }

    pub fn take_forwarded() -> Vec<std::path::PathBuf> {
        Vec::new()
    }
}

#[cfg(not(windows))]
pub use imp::*;
