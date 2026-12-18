use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use hound::{WavSpec, WavWriter};

use super::events::EventSink;
use super::session::EndSignal;
use super::status::SharedStatus;
use crate::error::{Error, Result};
use crate::models::RecordingProgress;

/// Progress events are never emitted faster than this, whatever the caller
/// asks for — a UI cannot repaint faster and the IPC channel is shared.
const MIN_PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

/// How often the writer wakes up when no samples arrive.
const IDLE_TICK: Duration = Duration::from_millis(500);

/// Silence from the driver after which a running microphone counts as gone.
/// Not every backend reports an unplugged device; some just stop calling.
const STALL_LIMIT: Duration = Duration::from_secs(5);

/// Samples a WAV file can describe: its sizes are 32-bit, and `hound` wraps
/// around instead of refusing. Leaves room for the header.
const MAX_WAV_SAMPLES: u64 = (u32::MAX as u64 - 128) / 2;

pub enum WriterMsg {
    /// A buffer of samples ready to hit the disk. The emptied `Vec` goes back
    /// to the capture callback for reuse.
    Samples(Vec<i16>),
    Finish,
}

pub struct WriterOptions {
    pub sample_rate: u32,
    pub channels: u16,
    /// Seconds of audio after which the recording ends itself (0 = never).
    pub max_duration: u32,
    /// Milliseconds between progress events (0 = none).
    pub progress_interval: u32,
}

impl WriterOptions {
    fn samples_per_second(&self) -> u64 {
        self.sample_rate as u64 * self.channels as u64
    }

    fn progress_interval(&self) -> Option<Duration> {
        (self.progress_interval > 0).then(|| {
            Duration::from_millis(self.progress_interval as u64).max(MIN_PROGRESS_INTERVAL)
        })
    }
}

/// What the writer shares with the rest of the recording.
pub struct WriterLinks {
    pub pool: mpsc::Sender<Vec<i16>>,
    /// False while paused, when no samples are expected.
    pub capturing: Arc<AtomicBool>,
    pub status: Arc<SharedStatus>,
    pub sink: EventSink,
    pub end: EndSignal,
}

/// Owns the thread that writes samples to disk, keeping file I/O out of the
/// realtime audio callback.
pub struct WriterHandle {
    tx: mpsc::Sender<WriterMsg>,
    thread: Option<JoinHandle<Result<()>>>,
}

impl WriterHandle {
    /// Creates the file and starts writing whatever arrives on `rx`.
    pub fn spawn(
        path: &Path,
        options: WriterOptions,
        links: WriterLinks,
        (tx, rx): (mpsc::Sender<WriterMsg>, mpsc::Receiver<WriterMsg>),
    ) -> Result<Self> {
        let writer = Writer::create(path, options, links)?;
        let thread = thread::spawn(move || writer.run(rx));
        Ok(Self {
            tx,
            thread: Some(thread),
        })
    }

    /// Writes out everything queued so far and finalizes the file.
    ///
    /// Sends an explicit message because dropping the sender is not enough:
    /// the capture callback holds another one, and on macOS cpal may keep
    /// that callback alive after its stream is gone.
    pub fn finish(&mut self) -> Result<()> {
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        let _ = self.tx.send(WriterMsg::Finish);
        thread
            .join()
            .unwrap_or_else(|_| Err(Error::Recording("The writer thread panicked".into())))
    }
}

impl Drop for WriterHandle {
    fn drop(&mut self) {
        if let Err(e) = self.finish() {
            log::error!("{e}");
        }
    }
}

struct Writer {
    wav: WavWriter<BufWriter<File>>,
    options: WriterOptions,
    links: WriterLinks,
    written: u64,
    /// Samples after which the recording has to end.
    limit: u64,
    peak: u16,
    /// Set once the recording has to end; later samples are discarded.
    closed: bool,
}

impl Writer {
    fn create(path: &Path, options: WriterOptions, links: WriterLinks) -> Result<Self> {
        let spec = WavSpec {
            channels: options.channels,
            sample_rate: options.sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let wav = WavWriter::create(path, spec)
            .map_err(|e| Error::Recording(format!("Failed to create WAV file: {e}")))?;

        let limit = match options.max_duration {
            0 => MAX_WAV_SAMPLES,
            seconds => (seconds as u64 * options.samples_per_second()).min(MAX_WAV_SAMPLES),
        };
        Ok(Self {
            wav,
            options,
            links,
            written: 0,
            limit,
            peak: 0,
            closed: false,
        })
    }

    fn run(mut self, rx: mpsc::Receiver<WriterMsg>) -> Result<()> {
        let progress_every = self.options.progress_interval();
        let tick = progress_every.unwrap_or(IDLE_TICK);
        let mut last_progress = Instant::now();
        // Counted in ticks rather than wall-clock time, so a laptop waking
        // from sleep is not mistaken for a dead microphone.
        let mut stalled = Duration::ZERO;

        loop {
            match rx.recv_timeout(tick) {
                Ok(WriterMsg::Samples(mut buffer)) => {
                    stalled = Duration::ZERO;
                    self.write(&buffer);
                    buffer.clear();
                    let _ = self.links.pool.send(buffer);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.expects_samples() {
                        stalled += tick;
                    } else {
                        stalled = Duration::ZERO;
                    }
                    if stalled >= STALL_LIMIT {
                        self.fail("the microphone stopped delivering audio");
                    }
                }
                Ok(WriterMsg::Finish) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }

            if progress_every.is_some_and(|interval| last_progress.elapsed() >= interval) {
                last_progress = Instant::now();
                self.links.sink.progress(&RecordingProgress {
                    duration_ms: self.duration_ms(),
                    peak: std::mem::take(&mut self.peak) as f32 / 32768.0,
                });
            }
        }

        self.wav
            .finalize()
            .map_err(|e| Error::Recording(format!("Failed to finalize WAV: {e}")))
    }

    fn write(&mut self, samples: &[i16]) {
        if self.closed {
            return;
        }
        let before = self.written;
        let room = (self.limit - before).min(samples.len() as u64) as usize;

        for &sample in &samples[..room] {
            if let Err(e) = self.wav.write_sample(sample) {
                self.fail(format!("failed writing audio: {e}"));
                break;
            }
            self.written += 1;
            self.peak = self.peak.max(sample.unsigned_abs());
        }
        self.links.status.set_duration(self.duration_ms());

        // Keeps the header current once per second of audio, so a crash costs
        // the last second instead of the whole recording.
        let second = self.options.samples_per_second();
        if !self.closed && before / second != self.written / second {
            if let Err(e) = self.wav.flush() {
                self.fail(format!("failed writing audio: {e}"));
            }
        }

        if !self.closed && self.written == self.limit {
            if self.limit == MAX_WAV_SAMPLES {
                self.fail("the recording reached the 4 GB a WAV file can hold");
            } else {
                self.closed = true;
                self.links.end.completed();
            }
        }
    }

    fn fail(&mut self, reason: impl Into<String>) {
        self.closed = true;
        self.links.end.failed(reason);
    }

    /// Whether a running microphone should be delivering right now. The first
    /// samples may take arbitrarily long — a Bluetooth headset connecting, or
    /// the user still reading the permission prompt.
    fn expects_samples(&self) -> bool {
        !self.closed && self.written > 0 && self.links.capturing.load(Ordering::Relaxed)
    }

    fn duration_ms(&self) -> u64 {
        self.written * 1000 / self.options.samples_per_second()
    }
}

#[cfg(test)]
mod tests {
    use super::super::session::RecorderCommand;
    use super::*;
    use std::path::PathBuf;

    const RATE: u32 = 16_000;

    struct Fixture {
        dir: PathBuf,
        path: PathBuf,
        end: EndSignal,
        commands: mpsc::Receiver<RecorderCommand>,
        pool: mpsc::Receiver<Vec<i16>>,
        events: mpsc::Receiver<(String, serde_json::Value)>,
        status: Arc<SharedStatus>,
        capturing: Arc<AtomicBool>,
        links: Option<WriterLinks>,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("audio-recorder-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let (command_tx, commands) = mpsc::channel();
            let (pool_tx, pool) = mpsc::channel();
            let (sink, events) = EventSink::recording();
            let end = EndSignal::new(1, command_tx);
            let status = Arc::new(SharedStatus::default());
            let capturing = Arc::new(AtomicBool::new(true));
            let links = WriterLinks {
                pool: pool_tx,
                capturing: Arc::clone(&capturing),
                status: Arc::clone(&status),
                sink,
                end: end.clone(),
            };
            Self {
                path: dir.join("take.wav"),
                dir,
                end,
                commands,
                pool,
                events,
                status,
                capturing,
                links: Some(links),
            }
        }

        fn writer(&mut self, max_duration: u32) -> Writer {
            let options = WriterOptions {
                sample_rate: RATE,
                channels: 1,
                max_duration,
                progress_interval: 0,
            };
            Writer::create(&self.path, options, self.links.take().unwrap()).unwrap()
        }

        fn spawn(&mut self, progress_interval: u32) -> WriterHandle {
            let options = WriterOptions {
                sample_rate: RATE,
                channels: 1,
                max_duration: 0,
                progress_interval,
            };
            WriterHandle::spawn(
                &self.path,
                options,
                self.links.take().unwrap(),
                mpsc::channel(),
            )
            .unwrap()
        }

        fn ended_itself(&self) -> bool {
            matches!(self.commands.try_recv(), Ok(RecorderCommand::AutoStop(1)))
        }

        fn samples_on_disk(&self) -> u32 {
            hound::WavReader::open(&self.path).unwrap().len()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn duration_is_the_audio_that_reached_the_file() {
        let mut fixture = Fixture::new("duration");
        let mut writer = fixture.writer(0);
        writer.write(&vec![0; RATE as usize / 2]);

        assert_eq!(fixture.status.duration_ms(), 500);
        writer.wav.finalize().unwrap();
        assert_eq!(fixture.samples_on_disk(), RATE / 2);
    }

    #[test]
    fn max_duration_ends_the_recording_at_the_exact_sample() {
        let mut fixture = Fixture::new("limit");
        let mut writer = fixture.writer(1);

        writer.write(&vec![0; RATE as usize - 10]);
        assert!(!fixture.ended_itself());
        writer.write(&[0; 64]);
        assert!(fixture.ended_itself());
        assert_eq!(fixture.end.failure(), None);

        // The stream keeps delivering until the recording thread reacts.
        writer.write(&[0; 64]);
        assert!(!fixture.ended_itself(), "must only ask once");
        writer.wav.finalize().unwrap();
        assert_eq!(fixture.samples_on_disk(), RATE);
    }

    #[test]
    fn the_wav_size_limit_is_a_failure_not_a_wrapped_header() {
        let mut fixture = Fixture::new("wav-limit");
        let mut writer = fixture.writer(0);
        writer.written = MAX_WAV_SAMPLES - 4;
        writer.write(&[0; 8]);

        assert!(fixture.ended_itself());
        assert!(fixture.end.failure().unwrap().contains("4 GB"));
    }

    #[test]
    fn an_absurd_max_duration_is_still_capped_by_the_wav_limit() {
        let mut fixture = Fixture::new("overflow");
        assert_eq!(fixture.writer(u32::MAX).limit, MAX_WAV_SAMPLES);
    }

    #[test]
    fn a_failed_write_ends_the_recording_with_a_reason() {
        let mut fixture = Fixture::new("failure");
        let mut writer = fixture.writer(0);
        // An 8-bit file rejects these samples the way a full disk would.
        writer.wav = WavWriter::create(
            &fixture.path,
            WavSpec {
                channels: 1,
                sample_rate: RATE,
                bits_per_sample: 8,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        writer.write(&[i16::MAX; 16]);

        assert!(fixture.ended_itself());
        assert!(fixture.end.failure().unwrap().contains("failed writing"));
    }

    #[test]
    fn the_file_is_readable_before_it_is_finalized() {
        let mut fixture = Fixture::new("crash");
        let mut writer = fixture.writer(0);
        writer.write(&vec![7; RATE as usize]);

        // No finalize: this is what a crash would leave behind.
        assert_eq!(fixture.samples_on_disk(), RATE);
        std::mem::forget(writer);
    }

    #[test]
    fn only_an_active_microphone_can_stall() {
        let mut fixture = Fixture::new("stall");
        let mut writer = fixture.writer(0);
        assert!(!writer.expects_samples(), "still waiting for the first one");

        writer.write(&[0; 16]);
        assert!(writer.expects_samples());

        fixture.capturing.store(false, Ordering::Relaxed);
        assert!(!writer.expects_samples(), "paused");
    }

    #[test]
    fn a_microphone_that_goes_quiet_ends_the_recording() {
        let mut fixture = Fixture::new("quiet");
        let handle = fixture.spawn(0);
        handle.tx.send(WriterMsg::Samples(vec![1; 64])).unwrap();

        fixture
            .commands
            .recv_timeout(STALL_LIMIT * 2)
            .expect("nothing else would notice the device is gone");
        assert!(fixture
            .end
            .failure()
            .unwrap()
            .contains("stopped delivering"));
    }

    #[test]
    fn buffers_are_recycled_with_their_capacity() {
        let mut fixture = Fixture::new("recycle");
        let mut handle = fixture.spawn(0);
        handle
            .tx
            .send(WriterMsg::Samples(Vec::from([1; 64])))
            .unwrap();

        let recycled = fixture.pool.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(recycled.is_empty());
        assert!(recycled.capacity() >= 64);
        handle.finish().unwrap();
        assert_eq!(fixture.samples_on_disk(), 64);
    }

    #[test]
    fn dropping_the_handle_returns_even_if_the_callback_outlives_the_stream() {
        let mut fixture = Fixture::new("leak");
        let handle = fixture.spawn(0);
        // cpal may keep the capture callback, and its sender, forever.
        let _leaked = handle.tx.clone();

        let (done_tx, done_rx) = mpsc::channel();
        thread::spawn(move || {
            drop(handle);
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("drop must not wait for every sender to disappear");
    }

    #[test]
    fn progress_reports_the_loudest_sample_since_the_last_event() {
        let mut fixture = Fixture::new("progress");
        let mut handle = fixture.spawn(50);
        handle
            .tx
            .send(WriterMsg::Samples(Vec::from([100, -16_384, 200])))
            .unwrap();

        let next = || {
            let (event, payload) = fixture.events.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(event, "progress");
            payload["peak"].as_f64().unwrap()
        };
        assert_eq!(next(), 0.5);
        assert_eq!(next(), 0.0, "each window starts from silence");
        handle.finish().unwrap();
    }

    #[test]
    fn progress_is_off_by_default_and_clamped_when_on() {
        let interval = |progress_interval| {
            WriterOptions {
                sample_rate: RATE,
                channels: 1,
                max_duration: 0,
                progress_interval,
            }
            .progress_interval()
        };
        assert_eq!(interval(0), None);
        assert_eq!(interval(1), Some(MIN_PROGRESS_INTERVAL));
        assert_eq!(interval(100), Some(Duration::from_millis(100)));
    }
}
