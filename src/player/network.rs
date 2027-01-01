//! Cancellable network I/O and a bounded queue of compressed packets.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ffmpeg_next::format::context::Input;
use ffmpeg_next::{Packet, Rational};

const MAX_PACKETS: usize = 512;
const MAX_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_RECONNECT_ATTEMPTS: u32 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetworkOptions {
    pub auto_reconnect: bool,
    pub buffer_seconds: u32,
    pub timeout_seconds: u32,
}

impl Default for NetworkOptions {
    fn default() -> Self {
        Self {
            auto_reconnect: true,
            buffer_seconds: 2,
            timeout_seconds: 8,
        }
    }
}

impl NetworkOptions {
    pub fn normalized(self) -> Self {
        Self {
            auto_reconnect: self.auto_reconnect,
            buffer_seconds: self.buffer_seconds.clamp(1, 30),
            timeout_seconds: self.timeout_seconds.clamp(2, 60),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum NetworkStatus {
    Idle,
    Connecting,
    Buffering {
        buffered_seconds: f32,
        target_seconds: u32,
    },
    Playing {
        buffered_seconds: f32,
    },
    Reconnecting {
        attempt: u32,
        max_attempts: u32,
        delay_seconds: u32,
        error: String,
    },
    Failed(String),
}

pub fn is_network_source(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        "http://", "https://", "rtsp://", "rtmp://", "rtmps://", "tcp://", "udp://",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

pub fn reconnect_delay(attempt: u32) -> Duration {
    Duration::from_secs((1u64 << attempt.saturating_sub(1).min(4)).min(15))
}

/// The callback owns this token through an Arc, so neither a cancelled open
/// nor a detached worker can leave FFmpeg holding a dangling opaque pointer.
pub struct IoControl {
    started: Instant,
    cancelled: AtomicBool,
    wake: AtomicU64,
    active_wake: AtomicU64,
    deadline_ms: AtomicU64,
    timeout_seconds: AtomicU64,
}

impl IoControl {
    pub fn new(timeout_seconds: u32) -> Arc<Self> {
        Arc::new(Self {
            started: Instant::now(),
            cancelled: AtomicBool::new(false),
            wake: AtomicU64::new(0),
            active_wake: AtomicU64::new(0),
            deadline_ms: AtomicU64::new(u64::MAX),
            timeout_seconds: AtomicU64::new(u64::from(timeout_seconds.clamp(2, 60))),
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
    pub fn interrupt(&self) {
        self.wake.fetch_add(1, Ordering::AcqRel);
    }
    pub fn configure(&self, options: NetworkOptions) {
        self.timeout_seconds.store(
            u64::from(options.normalized().timeout_seconds),
            Ordering::Relaxed,
        );
    }
    pub fn begin(&self) {
        self.active_wake
            .store(self.wake.load(Ordering::Acquire), Ordering::Release);
        let deadline = self
            .elapsed_ms()
            .saturating_add(self.timeout_seconds.load(Ordering::Relaxed) * 1000);
        self.deadline_ms.store(deadline, Ordering::Release);
    }
    fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
    }
    pub fn interrupted(&self) -> bool {
        self.cancelled()
            || self.wake.load(Ordering::Acquire) != self.active_wake.load(Ordering::Acquire)
            || self.elapsed_ms() >= self.deadline_ms.load(Ordering::Acquire)
    }
}

pub fn open_input(path: &str, control: &Arc<IoControl>) -> anyhow::Result<Input> {
    super::init_ffmpeg()?;
    control.begin();
    let mut options = ffmpeg_next::Dictionary::new();
    let timeout_us = (control.timeout_seconds.load(Ordering::Relaxed) * 1_000_000).to_string();
    options.set("rw_timeout", &timeout_us);
    options.set("timeout", &timeout_us);
    // Let the player own retries so shutdown, pause and changing sources remain
    // responsive instead of disappearing inside a protocol reconnect loop.
    options.set("reconnect", "0");
    let callback = control.clone();
    ffmpeg_next::format::input_with_interrupt_and_dictionary(
        Path::new(path),
        move || callback.interrupted(),
        options,
    )
    .map_err(|error| anyhow::anyhow!("failed to open {path}: {error}"))
}

struct QueuedPacket {
    packet: Packet,
    epoch: u64,
    timestamp: Option<u64>,
    bytes: usize,
}

pub enum PacketPoll {
    Packet(Packet),
    Pending,
    Eof,
    Failed,
}

pub struct PacketReader {
    receiver: Receiver<QueuedPacket>,
    worker: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
    bytes: Arc<AtomicUsize>,
    packets: Arc<AtomicUsize>,
    read_head: Arc<AtomicU64>,
    consumed_head: Arc<AtomicU64>,
    timeline_initialized: Arc<AtomicBool>,
    target_us: Arc<AtomicU64>,
    eof: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    pub control: Arc<IoControl>,
}

impl PacketReader {
    pub fn start(
        input: Arc<Mutex<Input>>,
        control: Arc<IoControl>,
        options: NetworkOptions,
    ) -> Self {
        let (tx, rx) = mpsc::sync_channel::<QueuedPacket>(MAX_PACKETS);
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let epoch = Arc::new(AtomicU64::new(0));
        let bytes = Arc::new(AtomicUsize::new(0));
        let packets = Arc::new(AtomicUsize::new(0));
        let read_head = Arc::new(AtomicU64::new(0));
        let consumed_head = Arc::new(AtomicU64::new(0));
        let timeline_initialized = Arc::new(AtomicBool::new(false));
        let target_us = Arc::new(AtomicU64::new(
            u64::from(options.normalized().buffer_seconds) * 1_000_000,
        ));
        let eof = Arc::new(AtomicBool::new(false));
        let error = Arc::new(Mutex::new(None));
        let (time_bases, duration_us) = {
            let input = input.lock().unwrap();
            (
                input
                    .streams()
                    .map(|stream| stream.time_base())
                    .collect::<Vec<Rational>>(),
                input.duration().max(0) as u64,
            )
        };
        let worker = {
            let stop = stop.clone();
            let paused = paused.clone();
            let epoch = epoch.clone();
            let packets = packets.clone();
            let bytes = bytes.clone();
            let read_head = read_head.clone();
            let consumed_head = consumed_head.clone();
            let target_us = target_us.clone();
            let eof = eof.clone();
            let error = error.clone();
            let control = control.clone();
            let timeline_initialized = timeline_initialized.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) && !control.cancelled() {
                    if paused.load(Ordering::Acquire)
                        || eof.load(Ordering::Acquire)
                        || packets.load(Ordering::Acquire) >= MAX_PACKETS
                        || bytes.load(Ordering::Relaxed) >= MAX_BYTES
                        || read_head
                            .load(Ordering::Relaxed)
                            .saturating_sub(consumed_head.load(Ordering::Relaxed))
                            >= target_us.load(Ordering::Relaxed)
                    {
                        std::thread::sleep(Duration::from_millis(4));
                        continue;
                    }
                    let read_epoch = epoch.load(Ordering::Acquire);
                    let mut packet = Packet::empty();
                    let result = {
                        let mut input = input.lock().unwrap();
                        if paused.load(Ordering::Acquire) || stop.load(Ordering::Acquire) {
                            continue;
                        }
                        control.begin();
                        input.clear_interrupt();
                        packet.read(&mut input)
                    };
                    if stop.load(Ordering::Acquire) || control.cancelled() {
                        break;
                    }
                    if read_epoch != epoch.load(Ordering::Acquire) || paused.load(Ordering::Acquire)
                    {
                        continue;
                    }
                    match result {
                        Ok(()) => {
                            let timestamp = time_bases.get(packet.stream()).and_then(|base| {
                                packet
                                    .dts()
                                    .or(packet.pts())
                                    .map(|pts| packet_timestamp(pts, *base))
                            });
                            if let Some(timestamp) = timestamp {
                                // Live transports often begin at an arbitrary
                                // timestamp. That offset is not buffered media.
                                if !timeline_initialized.swap(true, Ordering::AcqRel) {
                                    consumed_head.store(timestamp, Ordering::Relaxed);
                                }
                                read_head.fetch_max(timestamp, Ordering::Relaxed);
                            }
                            let size = packet.size();
                            if size > MAX_BYTES {
                                *error.lock().unwrap() =
                                    Some("Network packet exceeds the 64 MiB buffer limit".into());
                                break;
                            }
                            while bytes.load(Ordering::Acquire) > 0
                                && bytes.load(Ordering::Acquire).saturating_add(size) > MAX_BYTES
                            {
                                if stop.load(Ordering::Acquire) || control.cancelled() {
                                    return;
                                }
                                if read_epoch != epoch.load(Ordering::Acquire) {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(4));
                            }
                            if read_epoch != epoch.load(Ordering::Acquire) {
                                continue;
                            }
                            bytes.fetch_add(size, Ordering::AcqRel);
                            packets.fetch_add(1, Ordering::AcqRel);
                            let mut queued = QueuedPacket {
                                packet,
                                epoch: read_epoch,
                                timestamp,
                                bytes: size,
                            };
                            loop {
                                if stop.load(Ordering::Acquire) || control.cancelled() {
                                    bytes.fetch_sub(size, Ordering::AcqRel);
                                    packets.fetch_sub(1, Ordering::AcqRel);
                                    return;
                                }
                                if read_epoch != epoch.load(Ordering::Acquire) {
                                    bytes.fetch_sub(size, Ordering::AcqRel);
                                    packets.fetch_sub(1, Ordering::AcqRel);
                                    break;
                                }
                                match tx.try_send(queued) {
                                    Ok(()) => break,
                                    Err(TrySendError::Full(value)) => {
                                        queued = value;
                                        std::thread::sleep(Duration::from_millis(4));
                                    }
                                    Err(TrySendError::Disconnected(_)) => {
                                        bytes.fetch_sub(size, Ordering::AcqRel);
                                        packets.fetch_sub(1, Ordering::AcqRel);
                                        return;
                                    }
                                }
                            }
                        }
                        Err(ffmpeg_next::Error::Eof) => {
                            // An unknown-length/live stream ending, or a finite
                            // response ending well before its advertised media
                            // duration, needs the same bounded reconnect path.
                            if duration_us == 0
                                || read_head.load(Ordering::Relaxed).saturating_add(1_000_000)
                                    < duration_us
                            {
                                *error.lock().unwrap() =
                                    Some("Network stream ended unexpectedly".into());
                                break;
                            }
                            eof.store(true, Ordering::Release);
                        }
                        Err(ffmpeg_next::Error::Exit)
                            if control.wake.load(Ordering::Acquire)
                                != control.active_wake.load(Ordering::Acquire) =>
                        {
                            std::thread::sleep(Duration::from_millis(4));
                        }
                        Err(ffmpeg_next::Error::Other { errno })
                            if errno == ffmpeg_next::error::EAGAIN =>
                        {
                            std::thread::sleep(Duration::from_millis(4));
                        }
                        Err(problem) => {
                            *error.lock().unwrap() =
                                Some(format!("Network read failed: {problem}"));
                            break;
                        }
                    }
                }
            })
        };
        Self {
            receiver: rx,
            worker: Some(worker),
            stop,
            paused,
            epoch,
            bytes,
            packets,
            read_head,
            consumed_head,
            timeline_initialized,
            target_us,
            eof,
            error,
            control,
        }
    }

    pub fn poll(&mut self) -> PacketPoll {
        loop {
            match self.receiver.try_recv() {
                Ok(queued) => {
                    self.bytes.fetch_sub(queued.bytes, Ordering::AcqRel);
                    self.packets.fetch_sub(1, Ordering::AcqRel);
                    if queued.epoch != self.epoch.load(Ordering::Acquire) {
                        continue;
                    }
                    if let Some(timestamp) = queued.timestamp {
                        self.consumed_head.fetch_max(timestamp, Ordering::Relaxed);
                    }
                    return PacketPoll::Packet(queued.packet);
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => {
                    return if self.error().is_some() {
                        PacketPoll::Failed
                    } else if self.eof.load(Ordering::Acquire) {
                        PacketPoll::Eof
                    } else {
                        PacketPoll::Pending
                    };
                }
            }
        }
    }

    pub fn prepare_seek(&mut self, target: Duration) {
        self.paused.store(true, Ordering::Release);
        self.control.interrupt();
        self.epoch.fetch_add(1, Ordering::AcqRel);
        while let Ok(packet) = self.receiver.try_recv() {
            self.bytes.fetch_sub(packet.bytes, Ordering::AcqRel);
            self.packets.fetch_sub(1, Ordering::AcqRel);
        }
        let micros = target.as_micros().min(u128::from(u64::MAX)) as u64;
        self.read_head.store(micros, Ordering::Relaxed);
        self.consumed_head.store(micros, Ordering::Relaxed);
        self.timeline_initialized.store(true, Ordering::Release);
    }
    pub fn finish_seek(&self) {
        self.eof.store(false, Ordering::Release);
        self.paused.store(false, Ordering::Release);
    }
    pub fn configure(&self, options: NetworkOptions) {
        self.control.configure(options);
        self.target_us.store(
            u64::from(options.normalized().buffer_seconds) * 1_000_000,
            Ordering::Relaxed,
        );
    }
    pub fn buffered_seconds(&self) -> f32 {
        self.read_head
            .load(Ordering::Relaxed)
            .saturating_sub(self.consumed_head.load(Ordering::Relaxed)) as f32
            / 1_000_000.0
    }
    pub fn primed(&self) -> bool {
        self.error().is_some()
            || self.eof.load(Ordering::Acquire)
            || self.packets.load(Ordering::Acquire) >= MAX_PACKETS
            || self.bytes.load(Ordering::Relaxed) >= MAX_BYTES
            || self.buffered_seconds() + 0.05
                >= self.target_us.load(Ordering::Relaxed) as f32 / 1_000_000.0
    }
    pub fn error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|error| error.clone())
    }
}

impl Drop for PacketReader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.control.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn packet_timestamp(timestamp: i64, time_base: Rational) -> u64 {
    let micros = timestamp as f64 * f64::from(time_base.numerator())
        / f64::from(time_base.denominator().max(1))
        * 1_000_000.0;
    micros.max(0.0).min(u64::MAX as f64) as u64
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    /// A real loopback endpoint with range support, so FFmpeg can probe and
    /// seek it without an external service or fixture download.
    pub(crate) struct TestServer {
        pub url: String,
        pub connected: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
        worker: Option<JoinHandle<()>>,
    }

    impl TestServer {
        pub fn new(body: Option<Vec<u8>>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}/video.y4m", listener.local_addr().unwrap());
            let stop = Arc::new(AtomicBool::new(false));
            let connected = Arc::new(AtomicBool::new(false));
            let worker_stop = stop.clone();
            let worker_connected = connected.clone();
            let worker = std::thread::spawn(move || {
                while !worker_stop.load(Ordering::Acquire) {
                    let (mut stream, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                        Err(_) => break,
                    };
                    stream
                        .set_read_timeout(Some(Duration::from_millis(100)))
                        .unwrap();
                    stream
                        .set_write_timeout(Some(Duration::from_millis(100)))
                        .unwrap();
                    let mut request = Vec::new();
                    let mut buffer = [0; 1024];
                    while !worker_stop.load(Ordering::Acquire)
                        && !request.windows(4).any(|bytes| bytes == b"\r\n\r\n")
                        && request.len() < 8192
                    {
                        match stream.read(&mut buffer) {
                            Ok(0) => break,
                            Ok(count) => request.extend_from_slice(&buffer[..count]),
                            Err(error)
                                if matches!(
                                    error.kind(),
                                    std::io::ErrorKind::WouldBlock
                                        | std::io::ErrorKind::TimedOut
                                        | std::io::ErrorKind::Interrupted
                                ) => {}
                            Err(_) => break,
                        }
                    }
                    // The short socket timeout only polls for fixture shutdown.
                    // Responding to a partial request can leave unread headers
                    // on the socket and turn an otherwise valid reply into a reset.
                    if !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                        continue;
                    }
                    worker_connected.store(true, Ordering::Release);
                    if let Some(body) = body.as_ref() {
                        let request = String::from_utf8_lossy(&request);
                        let offset = request
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("range: bytes=")
                                    .and_then(|range| {
                                        range.split('-').next()?.parse::<usize>().ok()
                                    })
                            })
                            .unwrap_or(0)
                            .min(body.len());
                        let header = if offset > 0 {
                            format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n", body.len() - offset, offset, body.len().saturating_sub(1), body.len())
                        } else {
                            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n", body.len())
                        };
                        'response: for mut remaining in [header.as_bytes(), &body[offset..]] {
                            while !remaining.is_empty() && !worker_stop.load(Ordering::Acquire) {
                                match stream.write(remaining) {
                                    Ok(0) => break 'response,
                                    Ok(count) => remaining = &remaining[count..],
                                    Err(error)
                                        if matches!(
                                            error.kind(),
                                            std::io::ErrorKind::WouldBlock
                                                | std::io::ErrorKind::TimedOut
                                                | std::io::ErrorKind::Interrupted
                                        ) => {}
                                    Err(_) => break 'response,
                                }
                            }
                        }
                    } else {
                        // Send no response until cancellation/timeout closes the
                        // client: this exercises FFmpeg's blocking open path.
                        while !worker_stop.load(Ordering::Acquire) {
                            match stream.read(&mut buffer) {
                                Ok(0) => break,
                                Ok(_) => {}
                                Err(error)
                                    if matches!(
                                        error.kind(),
                                        std::io::ErrorKind::WouldBlock
                                            | std::io::ErrorKind::TimedOut
                                            | std::io::ErrorKind::Interrupted
                                    ) => {}
                                Err(_) => break,
                            }
                        }
                    }
                }
            });
            Self {
                url,
                connected,
                stop,
                worker: Some(worker),
            }
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    pub(crate) fn test_video(frames: usize, fps: usize) -> Vec<u8> {
        let mut body = format!("YUV4MPEG2 W2 H2 F{fps}:1 Ip A1:1 C420\n").into_bytes();
        for _ in 0..frames {
            body.extend_from_slice(b"FRAME\n\x10\x10\x10\x10\x80\x80");
        }
        body
    }

    pub(crate) fn wait_until(mut condition: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(4);
        while !condition() {
            assert!(
                Instant::now() < until,
                "local network operation did not finish"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn loopback_server_waits_for_complete_request_headers() {
        let server = TestServer::new(Some(b"test response".to_vec()));
        let mut stream = TcpStream::connect(
            server
                .url
                .strip_prefix("http://")
                .unwrap()
                .split('/')
                .next()
                .unwrap(),
        )
        .unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream
            .write_all(b"GET /video.y4m HTTP/1.1\r\nHost: localhost\r\n")
            .unwrap();
        std::thread::sleep(Duration::from_millis(250));
        assert!(!server.connected.load(Ordering::Acquire));
        stream.write_all(b"\r\n").unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(response.ends_with("\r\n\r\ntest response"));
    }

    #[test]
    fn stalled_http_open_is_cancelled_promptly() {
        let server = TestServer::new(None);
        let control = IoControl::new(8);
        let worker_control = control.clone();
        let url = server.url.clone();
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _ = tx.send(open_input(&url, &worker_control).is_err());
        });
        wait_until(|| server.connected.load(Ordering::Acquire));
        let cancelled_at = Instant::now();
        control.cancel();
        assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap());
        assert!(cancelled_at.elapsed() < Duration::from_secs(2));
        worker.join().unwrap();
    }

    #[test]
    fn stalled_http_open_obeys_the_configured_timeout() {
        let server = TestServer::new(None);
        let started = Instant::now();
        assert!(open_input(&server.url, &IoControl::new(2)).is_err());
        assert!(started.elapsed() >= Duration::from_millis(1500));
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn http_packet_prefetch_stops_at_the_packet_limit() {
        crate::player::init_ffmpeg().unwrap();
        let server = TestServer::new(Some(test_video(800, 1000)));
        let control = IoControl::new(2);
        let input = Arc::new(Mutex::new(open_input(&server.url, &control).unwrap()));
        let options = NetworkOptions {
            buffer_seconds: 30,
            ..NetworkOptions::default()
        };
        let reader = PacketReader::start(input, control, options);
        wait_until(|| reader.primed());
        assert!(reader.error().is_none(), "{:?}", reader.error());
        assert_eq!(reader.packets.load(Ordering::Acquire), MAX_PACKETS);
        assert!(reader.bytes.load(Ordering::Acquire) <= MAX_BYTES);
        assert!(reader.buffered_seconds() < 1.0);
    }
    #[test]
    fn network_detection_excludes_local_and_file_paths() {
        for source in [
            "https://example.com/video.mkv",
            "RTSP://camera/live",
            "udp://127.0.0.1:1234",
        ] {
            assert!(is_network_source(source));
        }
        for source in [r"C:\Videos\a.mkv", "file:///C:/a.mkv", "a.mkv"] {
            assert!(!is_network_source(source));
        }
    }
    #[test]
    fn retry_backoff_and_options_are_bounded() {
        assert_eq!(
            (1..=6)
                .map(|attempt| reconnect_delay(attempt).as_secs())
                .collect::<Vec<_>>(),
            vec![1, 2, 4, 8, 15, 15]
        );
        let options = NetworkOptions {
            auto_reconnect: false,
            buffer_seconds: 999,
            timeout_seconds: 0,
        }
        .normalized();
        assert_eq!(options.buffer_seconds, 30);
        assert_eq!(options.timeout_seconds, 2);
        assert!(!options.auto_reconnect);
    }
    #[test]
    fn cancellation_and_wakeup_interrupt_io_without_waiting_for_timeout() {
        let control = IoControl::new(8);
        control.begin();
        assert!(!control.interrupted());
        control.interrupt();
        assert!(control.interrupted());
        control.begin();
        assert!(!control.interrupted());
        control.cancel();
        control.begin();
        assert!(control.interrupted());
    }
}
