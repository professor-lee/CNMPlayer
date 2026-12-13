//! CoreAudio 和 WASAPI 的可更换输出流。常驻混音器保留曲目与进度。
//! 空转、旧设备析构、重采样器初始化均由同一后台线程串行完成；
//! 驱动下载的应用线程不获取样本锁，也不等待旧设备回调退出。

use anyhow::Context;
use anyhow::Result;
use parking_lot::Mutex;
use rodio::ChannelCount;
use rodio::MixerDeviceSink;
use rodio::Sample;
use rodio::SampleRate;
use rodio::Source;
use rodio::mixer::Mixer;
use rodio::mixer::MixerSource;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::Duration;

/// 每次加锁从常驻混音器取多少帧。按整帧取，换流时新流不会从半帧开始而左右声道错位。
const FRAMES_PER_PULL: usize = 256;
/// 空转线程每次拉取的帧数（约 20 ms）；rodio 每 5 ms 输出检查一次跳转与停止。
const IDLE_FRAMES_PER_PULL: usize = 1024;

/// 标记只属于一条物理设备流，失效后不再复用。
#[derive(Clone, Default)]
pub(super) struct OutputLoss(Arc<LossState>);

#[derive(Default)]
struct LossState {
    lost: AtomicBool,
    wake: OnceLock<Sender<Command>>,
}

impl OutputLoss {
    pub(crate) fn mark_lost(&self) {
        if !self.0.lost.swap(true, Ordering::AcqRel)
            && let Some(wake) = self.0.wake.get()
        {
            let _ = wake.send(Command::Lost);
        }
    }

    pub(crate) fn is_lost(&self) -> bool {
        self.0.lost.load(Ordering::Acquire)
    }
}

pub(crate) struct OutputSink {
    device: MixerDeviceSink,
    mixer: Mixer,
    idle: IdlePump,
}

impl OutputSink {
    pub(crate) fn new(device: MixerDeviceSink, loss: OutputLoss) -> Result<Self> {
        let config = device.config();
        let (mixer, source) = rodio::mixer::mixer(config.channel_count(), config.sample_rate());
        let idle = IdlePump::spawn(source)?;
        idle.attach(device.mixer().clone(), loss, None)?;
        Ok(Self {
            device,
            mixer,
            idle,
        })
    }

    pub(crate) fn mixer(&self) -> &Mixer {
        &self.mixer
    }

    pub(super) fn output_paused(&self) -> impl Fn() -> bool + Send + 'static + use<> {
        let idle = self.idle.pulling.clone();
        move || idle.load(Ordering::Acquire)
    }

    pub(super) fn reattach(&mut self, device: MixerDeviceSink, loss: OutputLoss) -> Result<()> {
        let old = std::mem::replace(&mut self.device, device);
        self.idle
            .attach(self.device.mixer().clone(), loss, Some(Box::new(old)))
    }
}

enum Command {
    Attach {
        mixer: Mixer,
        loss: OutputLoss,
        retired: Option<Box<MixerDeviceSink>>,
    },
    Lost,
    Shutdown,
}

struct IdlePump {
    commands: Sender<Command>,
    pulling: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl IdlePump {
    fn spawn(source: MixerSource) -> Result<Self> {
        let (commands, receiver) = mpsc::channel();
        let pulling = Arc::new(AtomicBool::new(true));
        let gate = pulling.clone();
        let handle = std::thread::Builder::new()
            .name("cnmplayer-output".into())
            .spawn(move || run_output(receiver, source, gate))
            .context(crate::status::localized(
                "无法启动音频输出线程",
                "Failed to start audio output thread",
            ))?;
        Ok(Self {
            commands,
            pulling,
            handle: Some(handle),
        })
    }

    fn attach(
        &self,
        mixer: Mixer,
        loss: OutputLoss,
        retired: Option<Box<MixerDeviceSink>>,
    ) -> Result<()> {
        let _ = loss.0.wake.set(self.commands.clone());
        self.commands
            .send(Command::Attach {
                mixer,
                loss,
                retired,
            })
            .map_err(|_| {
                anyhow::anyhow!(
                    "{}",
                    crate::status::localized(
                        "音频输出线程已退出",
                        "Audio output thread has stopped",
                    )
                )
            })
    }
}

impl Drop for IdlePump {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Shutdown);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run_output(receiver: Receiver<Command>, source: MixerSource, pulling: Arc<AtomicBool>) {
    let samples = IDLE_FRAMES_PER_PULL * usize::from(source.channels().get());
    let period = Duration::from_secs_f64(
        IDLE_FRAMES_PER_PULL as f64 / f64::from(source.sample_rate().get()),
    );
    let source = Arc::new(Mutex::new(source));
    let mut current: Option<OutputLoss> = None;
    loop {
        let command = if current.as_ref().is_some_and(OutputLoss::is_lost) {
            pulling.store(true, Ordering::Release);
            match receiver.recv_timeout(period) {
                Ok(command) => command,
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    let mut samples_source = source.lock();
                    for _ in 0..samples {
                        let _ = samples_source.next();
                    }
                    continue;
                }
            }
        } else {
            let Ok(command) = receiver.recv() else { return };
            command
        };
        match command {
            Command::Shutdown => return,
            Command::Lost => continue,
            Command::Attach {
                mixer,
                loss,
                retired,
            } => {
                // WASAPI 的 Stream::drop 会 join 旧回调；重采样器构造也可能同步取样。
                // 两者都只能在这里发生，且不与一次空转拉取并行。
                drop(retired);
                let shared = SharedSource::new(source.clone(), loss.clone());
                pulling.store(loss.is_lost(), Ordering::Release);
                mixer.add(shared);
                current = Some(loss);
            }
        }
    }
}

/// 设备流里的一路输入：从常驻混音器成块取样本。混音器空了也输出静音而不是结束，
/// 否则设备流会把这一路移除，之后再接上的 `Player` 就没有声音。
struct SharedSource {
    inner: Arc<Mutex<MixerSource>>,
    loss: OutputLoss,
    channels: ChannelCount,
    sample_rate: SampleRate,
    /// 整帧数的样本块；`pos` 到末尾时整块重取。
    buffer: Box<[Sample]>,
    pos: usize,
}

impl SharedSource {
    fn new(inner: Arc<Mutex<MixerSource>>, loss: OutputLoss) -> Self {
        let (channels, sample_rate) = {
            let source = inner.lock();
            (source.channels(), source.sample_rate())
        };
        let len = FRAMES_PER_PULL * usize::from(channels.get());
        Self {
            inner,
            loss,
            channels,
            sample_rate,
            buffer: vec![0.0; len].into_boxed_slice(),
            pos: len,
        }
    }

    fn refill(&mut self) {
        self.pos = 0;
        if self.loss.is_lost() {
            self.buffer.fill(0.0);
            return;
        }
        let mut source = self.inner.lock();
        if self.loss.is_lost() {
            self.buffer.fill(0.0);
            return;
        }
        for slot in self.buffer.iter_mut() {
            *slot = source.next().unwrap_or(0.0);
        }
    }
}

impl Iterator for SharedSource {
    type Item = Sample;

    fn next(&mut self) -> Option<Sample> {
        if self.pos == self.buffer.len() {
            self.refill();
        }
        let sample = self.buffer[self.pos];
        self.pos += 1;
        Some(sample)
    }
}

impl Source for SharedSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests;
