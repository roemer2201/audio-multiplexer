//! WASAPI loopback capture of a render endpoint.
//!
//! The captured stream is converted to the canonical format (interleaved
//! stereo f32 at the source endpoint's mix rate) before it is handed to the
//! sink.
//!
//! Loopback specifics (see
//! https://learn.microsoft.com/en-us/windows/win32/coreaudio/loopback-recording):
//! - Windows 10 1703 and later support event-driven loopback. We poll
//!   every 5 ms against a 200 ms buffer to share the same bounded wait
//!   for audio and stop requests even when the source is idle.
//! - The audio engine only produces loopback packets while at least one
//!   stream is playing on the endpoint; during silence no packets arrive and
//!   the canonical timeline simply pauses. Downstream consumers must handle
//!   such gaps (the render side rebuffers).

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_LOOPBACK, IAudioCaptureClient,
};

use crate::com::ComGuard;
use crate::devices::{self, MixFormat, StreamSampleKind};
use crate::mix::StereoMix;

/// Sleep between capture polls; small compared to the capture buffer.
pub const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Capture buffer duration in 100 ns units (200 ms).
const BUFFER_DURATION_HNS: i64 = 2_000_000;

pub struct LoopbackCapture {
    handle: devices::ClientHandle,
    capture: IAudioCaptureClient,
    kind: StreamSampleKind,
    mix: StereoMix,
    scratch: Vec<f32>,
    pub frames_captured: u64,
    pub discontinuities: u64,
}

impl LoopbackCapture {
    /// Opens a loopback capture on the endpoint. COM must be initialized on
    /// the calling thread, which must also keep driving `drain`.
    pub fn open(device_id: &str) -> Result<Self> {
        let device = devices::get_device(device_id).context("opening source device")?;
        let handle = devices::activate_client(&device).context("activating source device")?;
        let kind = handle.format.stream_kind().with_context(|| {
            format!(
                "unsupported source mix format ({}); only 32-bit float and 16-bit PCM are supported",
                handle.format
            )
        })?;
        let mix = StereoMix::new(handle.format.channels, handle.format.channel_mask)?;
        unsafe {
            handle.client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                BUFFER_DURATION_HNS,
                0,
                handle.format_ptr(),
                None,
            )?;
        }
        let capture: IAudioCaptureClient = unsafe { handle.client.GetService()? };
        Ok(Self {
            handle,
            capture,
            kind,
            mix,
            scratch: Vec::new(),
            frames_captured: 0,
            discontinuities: 0,
        })
    }

    pub fn format(&self) -> &MixFormat {
        &self.handle.format
    }

    pub fn start(&self) -> Result<()> {
        unsafe { self.handle.client.Start()? };
        Ok(())
    }

    pub fn stop(&self) -> Result<()> {
        unsafe { self.handle.client.Stop()? };
        Ok(())
    }

    /// Drains all pending capture packets. Each packet is converted to
    /// interleaved stereo f32 and passed to `sink` in order.
    pub fn drain(&mut self, sink: &mut dyn FnMut(&[f32])) -> Result<()> {
        unsafe {
            loop {
                if self.capture.GetNextPacketSize()? == 0 {
                    return Ok(());
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames: u32 = 0;
                let mut flags: u32 = 0;
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                // AUDCLNT_S_BUFFER_EMPTY is a successful HRESULT. No
                // packet was acquired and the data pointer may be null.
                if frames == 0 {
                    return Ok(());
                }
                if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                    self.discontinuities += 1;
                }
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                self.scratch.clear();
                self.scratch.reserve(frames as usize * 2);
                if silent {
                    self.scratch.resize(frames as usize * 2, 0.0);
                } else {
                    if data.is_null() {
                        self.capture.ReleaseBuffer(frames)?;
                        anyhow::bail!("missing data in a non-silent capture packet");
                    }
                    let len = frames as usize * usize::from(self.handle.format.channels);
                    match self.kind {
                        StreamSampleKind::Float32 => self.mix.convert(
                            std::slice::from_raw_parts(data.cast::<f32>(), len),
                            |sample| sample,
                            &mut self.scratch,
                        ),
                        StreamSampleKind::Pcm16 => self.mix.convert(
                            std::slice::from_raw_parts(data.cast::<i16>(), len),
                            |sample| f32::from(sample) / 32768.0,
                            &mut self.scratch,
                        ),
                    }
                }
                self.capture.ReleaseBuffer(frames)?;
                self.frames_captured += frames as u64;
                sink(&self.scratch);
            }
        }
    }
}

/// Records the loopback stream of `device_id` into a WAV file (stereo f32 at
/// the source mix rate). Runs for `seconds` of wall-clock time; the WAV only
/// grows while audio is actually playing on the endpoint (loopback delivers
/// no packets during silence).
pub fn record_to_wav(device_id: &str, seconds: u64, path: &Path) -> Result<()> {
    let _com = ComGuard::new()?;
    let mut capture = LoopbackCapture::open(device_id)?;
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: capture.format().sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec)
        .with_context(|| format!("creating {}", path.display()))?;

    println!(
        "Recording {} s of loopback audio at {} into {} ...",
        seconds,
        capture.format(),
        path.display()
    );
    capture.start()?;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut pending: Vec<f32> = Vec::new();
    while Instant::now() < deadline {
        std::thread::sleep(POLL_INTERVAL);
        capture.drain(&mut |chunk| pending.extend_from_slice(chunk))?;
        for &sample in &pending {
            writer.write_sample(sample)?;
        }
        pending.clear();
    }
    capture.stop()?;
    writer.finalize()?;

    ensure!(
        capture.frames_captured > 0,
        "no audio was captured; loopback only delivers data while something is playing on the source endpoint"
    );
    println!(
        "Wrote {} frames ({:.1} s of audio), {} discontinuities.",
        capture.frames_captured,
        capture.frames_captured as f64 / f64::from(capture.format().sample_rate),
        capture.discontinuities
    );
    Ok(())
}
