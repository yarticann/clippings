use std::collections::HashSet;
use std::ffi::CString;
use std::ptr;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ffmpeg_sys_next as ff;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Resource,
    ID3D11Texture2D,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::core::Interface;
use windows_capture::dxgi_duplication_api::{
    DxgiDuplicationApi, DxgiDuplicationFormat, DxgiDuplicationFrame, Error as DxgiError,
};

use crate::replay::video_diagnostics::{EncoderSettings, VideoStats};
use crate::replay::{
    audio_capture::{CaptureEndpoint, CaptureKind},
    audio_devices::default_playback_endpoint,
    audio_pipeline::{
        AudioPipeline, AudioPipelineConfig, MicrophoneAudioSource, PlaybackAudioSource,
    },
    diagnostic_session::{DiagnosticWriter, SessionId, stream_identities},
    ffmpeg_packet::{CodecParameters, FfmpegPacket},
    multistream::{TimedPacket, VIDEO_STREAM_ID},
    qpc_clock::QpcClock,
    session::ReplaySession,
};
use crate::settings::{AudioSettings, CaptureResolution, NvencPreset};

fn elapsed_ns(start: Instant) -> u64 {
    start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
}

/// Sample once per report, on the video worker. These are process-wide counts.
fn process_resources() -> (Option<u32>, Option<usize>) {
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    #[repr(C)]
    struct MemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged_pool: usize,
        quota_paged_pool: usize,
        quota_peak_nonpaged_pool: usize,
        quota_nonpaged_pool: usize,
        pagefile: usize,
        peak_pagefile: usize,
        private_usage: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn K32GetProcessMemoryInfo(
            process: *mut std::ffi::c_void,
            counters: *mut MemoryCounters,
            size: u32,
        ) -> i32;
    }
    unsafe {
        let process = GetCurrentProcess();
        let mut handles = 0;
        let handles = GetProcessHandleCount(process, &mut handles)
            .ok()
            .map(|_| handles);
        let mut counters: MemoryCounters = std::mem::zeroed();
        counters.cb = std::mem::size_of::<MemoryCounters>() as u32;
        let memory = (K32GetProcessMemoryInfo(process.0, &mut counters, counters.cb) != 0)
            .then_some(counters.working_set);
        (handles, memory)
    }
}

unsafe fn encoder_option_id(
    context: *mut ff::AVCodecContext,
    name: &std::ffi::CStr,
) -> Option<i64> {
    let mut value = 0;
    let result = unsafe { ff::av_opt_get_int((*context).priv_data, name.as_ptr(), 0, &mut value) };
    (result >= 0).then_some(value)
}

/// Convert monotonic wall time into the encoder's 1/60-second time base.
/// The caller enforces strict monotonicity when multiple frames land in one tick.
fn elapsed_to_pts(elapsed: Duration, frame_rate: u32) -> i64 {
    let ticks = elapsed.as_nanos().saturating_mul(u128::from(frame_rate)) / 1_000_000_000;
    ticks.min(i64::MAX as u128) as i64
}

fn frame_interval(frame_rate: u32) -> Duration {
    Duration::from_nanos(1_000_000_000 / u64::from(frame_rate.max(1)))
}

fn nominal_frame_duration_us(frame_rate: u32) -> i64 {
    let rate = u64::from(frame_rate.max(1));
    ((1_000_000 + rate / 2) / rate) as i64
}

// A pending image must not wait through a full acquisition timeout when its
// encode slot is closer. DXGI takes whole milliseconds, rounded upward.
fn acquisition_timeout_ms(now: Instant, next_frame: Instant, pending: bool, maximum: u32) -> u32 {
    if !pending {
        return maximum;
    }
    let remaining = next_frame.saturating_duration_since(now);
    remaining
        .as_nanos()
        .div_ceil(1_000_000)
        .min(u128::from(maximum)) as u32
}

// Keeps an acquired DXGI update pending until the next permitted encode slot.
fn frame_slot_due(now: Instant, next_frame: &mut Instant, interval: Duration) -> bool {
    if now < *next_frame {
        return false;
    }
    *next_frame += interval;
    if *next_frame <= now {
        *next_frame = now + interval;
    }
    true
}

// Preserve the video timeline during static scenes without encoding duplicate
// frames at the full capture rate.
fn static_refresh_due(now: Instant, next_refresh: &mut Instant) -> bool {
    if now < *next_refresh {
        return false;
    }
    *next_refresh = now + Duration::from_secs(1);
    true
}

#[cfg(test)]
mod timing_tests {
    use super::{elapsed_to_pts, frame_interval};
    use std::time::{Duration, Instant};

    #[test]
    fn timestamps_track_elapsed_wall_time_in_sixty_hz_ticks() {
        assert_eq!(elapsed_to_pts(Duration::ZERO, 60), 0);
        assert_eq!(elapsed_to_pts(Duration::from_millis(500), 60), 30);
        assert_eq!(elapsed_to_pts(Duration::from_secs(1), 60), 60);
        assert_eq!(elapsed_to_pts(Duration::from_secs(10), 60), 600);
        assert_eq!(elapsed_to_pts(Duration::from_secs(1), 144), 144);
        assert_eq!(frame_interval(30).as_nanos(), 33_333_333);
        assert_eq!(frame_interval(60).as_nanos(), 16_666_666);
        assert_eq!(frame_interval(120).as_nanos(), 8_333_333);
        assert_eq!(frame_interval(144).as_nanos(), 6_944_444);
        assert_eq!(super::nominal_frame_duration_us(30), 33_333);
        assert_eq!(super::nominal_frame_duration_us(60), 16_667);
        assert_eq!(super::nominal_frame_duration_us(120), 8_333);
        assert_eq!(super::nominal_frame_duration_us(144), 6_944);
        for frame_rate in [30, 60, 120, 144] {
            assert_eq!(
                elapsed_to_pts(Duration::from_secs(1), frame_rate),
                frame_rate as i64
            );
        }
    }

    #[test]
    fn unchanged_desktop_intervals_are_not_compressed() {
        let before_idle = elapsed_to_pts(Duration::from_secs(2), 60);
        let after_idle = elapsed_to_pts(Duration::from_secs(7), 60);
        assert_eq!(after_idle - before_idle, 300);
    }
    #[test]
    fn early_dxgi_update_remains_pending_until_encode_deadline() {
        let start = Instant::now();
        let interval = super::frame_interval(60);
        let deadline = start + interval;
        let mut next_frame = deadline;
        assert!(!super::frame_slot_due(
            deadline - Duration::from_millis(1),
            &mut next_frame,
            interval
        ));
        assert_eq!(next_frame, deadline);
        assert!(super::frame_slot_due(deadline, &mut next_frame, interval));
        assert_eq!(next_frame, deadline + interval);
    }

    #[test]
    fn frame_pacing_recovers_after_a_long_stall() {
        let start = Instant::now();
        let interval = super::frame_interval(144);
        let deadline = start + interval;
        let now = deadline + Duration::from_millis(500);
        let mut next_frame = deadline;
        assert!(super::frame_slot_due(now, &mut next_frame, interval));
        assert_eq!(next_frame, now + interval);
    }

    #[test]
    fn frame_pacing_does_not_burst_after_a_missed_slot() {
        let deadline = Instant::now();
        let interval = super::frame_interval(60);
        let now = deadline + interval * 2;
        let mut next_frame = deadline;
        assert!(super::frame_slot_due(now, &mut next_frame, interval));
        assert_eq!(next_frame, now + interval);
    }

    #[test]
    fn pending_frame_wait_is_bounded_by_next_encode_slot() {
        let now = Instant::now();
        assert_eq!(
            super::acquisition_timeout_ms(now, now + Duration::from_millis(4), true, 17),
            4
        );
        assert_eq!(super::acquisition_timeout_ms(now, now, true, 17), 0);
        assert_eq!(super::acquisition_timeout_ms(now, now, false, 17), 17);
    }

    #[test]
    fn static_refresh_emits_at_most_once_per_second() {
        let start = Instant::now();
        let mut next_refresh = start + Duration::from_secs(1);
        assert!(!super::static_refresh_due(
            start + Duration::from_millis(999),
            &mut next_refresh
        ));
        let first_refresh = start + Duration::from_secs(1);
        assert!(super::static_refresh_due(first_refresh, &mut next_refresh));
        assert_eq!(next_refresh, first_refresh + Duration::from_secs(1));
        assert!(!super::static_refresh_due(
            first_refresh + Duration::from_millis(999),
            &mut next_refresh
        ));
    }
}

pub struct FfmpegD3d11Worker {
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<String>>,
    video_stats: Arc<Mutex<VideoStats>>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl FfmpegD3d11Worker {
    /// Starts the sole production capture path on a dedicated thread.
    /// The replay buffer is shared only for short packet insertion critical sections.
    pub fn start(
        replay: Arc<Mutex<ReplaySession>>,
        bitrate: i64,
        resolution: CaptureResolution,
        frame_rate: u32,
        audio_settings: AudioSettings,
        nvenc_preset: NvencPreset,
        display_id: Option<String>,
    ) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new("Initializing DXGI capture…".to_string()));
        let thread_stop = Arc::clone(&stop);
        let thread_status = Arc::clone(&status);
        let video_stats = Arc::new(Mutex::new(VideoStats::new(frame_rate)));
        let thread_video_stats = Arc::clone(&video_stats);
        let thread = thread::Builder::new()
            .name("clippings-dxgi-nvenc".into())
            .spawn(move || {
                let mut health =
                    crate::runtime_health::WorkerGuard::enter(crate::runtime_health::Loop::Capture);
                let result = capture_loop(
                    thread_stop,
                    replay,
                    bitrate,
                    resolution,
                    frame_rate,
                    audio_settings,
                    nvenc_preset,
                    display_id,
                    Arc::clone(&thread_status),
                    thread_video_stats,
                );
                if let Err(error) = &result {
                    health.fail(&format!("Capture: {error}"));
                }
                if let Ok(mut value) = thread_status.lock() {
                    *value = match &result {
                        Ok(()) => "Capture stopped".into(),
                        Err(error) => format!("Capture error: {error}"),
                    };
                }
                result
            })
            .map_err(|error| format!("Could not start capture worker: {error}"))?;
        Ok(Self {
            stop,
            status,
            video_stats,
            thread: Some(thread),
        })
    }

    pub fn status(&self) -> Arc<Mutex<String>> {
        Arc::clone(&self.status)
    }

    pub fn video_stats(&self) -> Arc<Mutex<VideoStats>> {
        Arc::clone(&self.video_stats)
    }

    pub fn stop(mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::Release);
        self.join()
    }

    fn join(&mut self) -> Result<(), String> {
        match self.thread.take() {
            Some(thread) => thread
                .join()
                .map_err(|_| "Capture worker panicked".to_string())?,
            None => Ok(()),
        }
    }
}

impl Drop for FfmpegD3d11Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Runs mixing and AAC encoding independently from the DXGI/NVENC loop.
/// WASAPI capture workers feed bounded queues; this worker consumes them on a
/// fixed 20 ms cadence and inserts completed packets into the replay buffer.
struct AudioWorker {
    stop: Arc<AtomicBool>,
    failure: Arc<Mutex<Option<String>>>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl AudioWorker {
    fn start(
        replay: Arc<Mutex<ReplaySession>>,
        config: AudioPipelineConfig,
        session_id: SessionId,
        qpc_frequency: u64,
        status: Arc<Mutex<String>>,
        capture_label: String,
        video_stats: Arc<Mutex<VideoStats>>,
    ) -> Result<(Self, CodecParameters, ff::AVRational), String> {
        let stop = Arc::new(AtomicBool::new(false));
        let failure = Arc::new(Mutex::new(None));
        let thread_stop = Arc::clone(&stop);
        let thread_failure = Arc::clone(&failure);
        let (init_tx, init_rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("clippings-audio-mix-aac".into())
            .spawn(move || {
                let mut health =
                    crate::runtime_health::WorkerGuard::enter(crate::runtime_health::Loop::Audio);
                let result = run_audio_worker(
                    thread_stop,
                    replay,
                    config,
                    session_id,
                    qpc_frequency,
                    status,
                    capture_label,
                    video_stats,
                    init_tx,
                );
                if let Err(error) = &result {
                    health.fail(&format!("Audio: {error}"));
                    if let Ok(mut value) = thread_failure.lock() {
                        *value = Some(error.clone());
                    }
                }
                result
            })
            .map_err(|error| format!("Could not start audio worker: {error}"))?;

        let worker = Self {
            stop,
            failure,
            thread: Some(thread),
        };
        match init_rx.recv() {
            Ok(Ok((parameters, time_base))) => Ok((worker, parameters, time_base)),
            Ok(Err(error)) => {
                let _ = worker.stop();
                Err(error)
            }
            Err(_) => {
                let _ = worker.stop();
                Err("Audio worker exited before encoder initialization completed".into())
            }
        }
    }

    fn check_error(&self) -> Result<(), String> {
        let failure = self
            .failure
            .lock()
            .map_err(|_| "Audio worker error state was poisoned".to_string())?
            .clone();
        match failure {
            Some(error) => Err(format!("Audio worker failed: {error}")),
            None => Ok(()),
        }
    }

    fn stop(mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::Release);
        match self.thread.take() {
            Some(thread) => thread
                .join()
                .map_err(|_| "Audio worker panicked".to_string())?,
            None => Ok(()),
        }
    }
}

impl Drop for AudioWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run_audio_worker(
    stop: Arc<AtomicBool>,
    replay: Arc<Mutex<ReplaySession>>,
    config: AudioPipelineConfig,
    session_id: SessionId,
    qpc_frequency: u64,
    status: Arc<Mutex<String>>,
    capture_label: String,
    video_stats: Arc<Mutex<VideoStats>>,
    init_sender: mpsc::SyncSender<Result<(CodecParameters, ff::AVRational), String>>,
) -> Result<(), String> {
    let qpc_origin_us = config.qpc_origin_us;
    let microphone_holdback = if config.microphone.as_ref().is_some_and(|m| m.enabled) {
        MICROPHONE_HOLDBACK
    } else {
        Duration::ZERO
    };
    let (mut diagnostics, mut diagnostic_error) =
        match DiagnosticWriter::start(session_id, stream_identities(&config)) {
            Ok(writer) => (Some(writer), None),
            Err(error) => (None, Some(error)),
        };
    if let Some(writer) = &mut diagnostics {
        writer.set_video_stats(Arc::clone(&video_stats));
    }
    let mut pipeline = match AudioPipeline::new(config) {
        Ok(pipeline) => pipeline,
        Err(error) => {
            let _ = init_sender.send(Err(error.clone()));
            return Err(error);
        }
    };
    // Align after WASAPI workers have initialized, not before they start.
    let mut capture_start_qpc = 0i64;
    if let Err(error) = unsafe { QueryPerformanceCounter(&mut capture_start_qpc) } {
        let message = format!("QueryPerformanceCounter failed: {error}");
        let _ = init_sender.send(Err(message.clone()));
        return Err(message);
    }
    let qpc_clock = match QpcClock::new(qpc_frequency) {
        Ok(clock) => clock,
        Err(error) => {
            let message = error.to_string();
            let _ = init_sender.send(Err(message.clone()));
            return Err(message);
        }
    };
    let start_pts_us = match qpc_clock.to_microseconds(capture_start_qpc) {
        Ok(timestamp) => timestamp.saturating_sub(qpc_origin_us),
        Err(error) => {
            let message = error.to_string();
            let _ = init_sender.send(Err(message.clone()));
            return Err(message);
        }
    };
    if let Err(error) = pipeline.set_start_pts_us(start_pts_us) {
        let _ = init_sender.send(Err(error.clone()));
        return Err(error);
    }
    let parameters = match pipeline.codec_parameters() {
        Ok(parameters) => parameters,
        Err(error) => {
            let _ = init_sender.send(Err(error.clone()));
            return Err(error);
        }
    };
    let time_base = pipeline.time_base();
    init_sender
        .send(Ok((parameters, time_base)))
        .map_err(|_| "Capture coordinator disconnected during audio initialization".to_string())?;

    // Delay *rendering*, keeping the shared QPC positions unchanged. Capture
    // continues on its own threads while the microphone endpoint delivers.
    let mut next_tick = Instant::now() + Duration::from_millis(20) + microphone_holdback;
    let mut last_diagnostics = Instant::now();
    let mut microphone_trace = Vec::new();
    let mut audio_warning: Option<String> = None;
    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        if now < next_tick {
            thread::sleep(next_tick - now);
            continue;
        }

        crate::runtime_health::progress(crate::runtime_health::Loop::Audio);
        let mut tick = pipeline.tick()?;
        if let Some(trace) = tick.mic_trace.take() {
            microphone_trace.push(trace);
        }
        for warning in tick.errors.drain(..) {
            audio_warning = Some(warning.clone());
        }
        if last_diagnostics.elapsed() >= Duration::from_secs(1) {
            let streams = pipeline.diagnostics();
            let microphone = pipeline.microphone_diagnostics();
            let (capture, late) = crate::replay::audio_diagnostics::summarize(&streams);
            if let Some(writer) = &mut diagnostics {
                writer.set_microphone_stats(microphone.clone());
                writer.set_mix_signal(pipeline.mix_signal_diagnostics());
                writer.set_microphone_trace(std::mem::take(&mut microphone_trace));
                writer.submit(tick.pts_us, streams);
                diagnostic_error = writer.failure();
            }
            let peak_db = if tick.recording_peak > 0.000_001 {
                20.0 * tick.recording_peak.log10()
            } else {
                -120.0
            };
            if let Ok(mut value) = status.lock() {
                *value = format!(
                    "Capture active · {capture_label} · NVENC · audio peak {peak_db:.1} dBFS · capture drops {} · mixer drops {} · monitor drops {} · packets {} / frames {} · TS errors {} / discontinuities {} · frame gaps {} / overlaps {} · timestamp gaps {} / overlaps {} · late {} pkts / {} frames · timing max {:.3} ms / avg {:.3} ms",
                    tick.capture_dropped_blocks,
                    tick.mixer_dropped_blocks,
                    tick.monitor_dropped_blocks,
                    capture.packets,
                    capture.frames,
                    capture.timestamp_errors,
                    capture.discontinuities,
                    capture.gaps,
                    capture.overlaps,
                    capture.timestamp_gaps,
                    capture.timestamp_overlaps,
                    late.packets,
                    late.frames,
                    capture.max_deviation_ns as f64 / 1_000_000.0,
                    capture.rolling_mean_abs_ns as f64 / 1_000_000.0,
                );
                if let Some(error) = &diagnostic_error {
                    value.push_str(&format!(" · diagnostics unavailable: {error}"));
                }
                if let Some(warning) = &audio_warning {
                    value.push_str(&format!(" · Audio warning: {warning}"));
                }
                if let Ok(video) = video_stats.lock() {
                    value.push_str(&format!(
                        " · video acquired {} / submitted {} / encoded {} · PTS FPS {}",
                        video.acquired_frames,
                        video.submitted_frames,
                        video.encoded_frames,
                        video
                            .timestamp_fps
                            .map(|fps| format!("{fps:.2}"))
                            .unwrap_or_else(|| "unavailable".into()),
                    ));
                }
                if let Some(mic) = &microphone {
                    value.push_str(&format!(
                        " · microphone {:?} · {} frames · gain {:.2} · input peak {:.3} · post-gain peak {:.3} · full-scale samples {}",
                        mic.status, mic.levels.frames_received, mic.levels.applied_gain,
                        mic.levels.input_peak, mic.levels.post_gain_peak,
                        mic.levels.post_gain_samples_at_or_above_full_scale,
                    ));
                    if let Some(error) = &mic.last_error {
                        value.push_str(&format!(" · microphone error: {error}"));
                    }
                }
            }
            last_diagnostics = Instant::now();
        }
        push_audio_packets(&replay, tick.packets)?;
        next_tick += Duration::from_millis(20);
    }

    // Complete only windows ending before the stop time. The endpoint is
    // still running during the short holdback so its final packets can arrive.
    if !microphone_holdback.is_zero() {
        let mut ticks = 0i64;
        let mut qpc = 0i64;
        if unsafe { QueryPerformanceCounter(&mut qpc) }.is_ok() {
            if let Ok(stop_us) = qpc_clock.to_microseconds(qpc) {
                let remaining = stop_us
                    .saturating_sub(qpc_origin_us)
                    .saturating_sub(pipeline.next_pts_us());
                ticks = (remaining / 20_000).min(8) as i64;
            }
        }
        if ticks > 0 {
            thread::sleep(microphone_holdback);
            for _ in 0..ticks {
                let mut tick = pipeline.tick()?;
                if let Some(trace) = tick.mic_trace.take() {
                    microphone_trace.push(trace);
                }
                push_audio_packets(&replay, tick.packets)?;
            }
        }
    }
    if !microphone_trace.is_empty() {
        if let Some(writer) = &mut diagnostics {
            writer.set_microphone_trace(microphone_trace);
            writer.set_microphone_stats(pipeline.microphone_diagnostics());
            writer.set_mix_signal(pipeline.mix_signal_diagnostics());
            writer.submit(pipeline.next_pts_us(), pipeline.diagnostics());
        }
    }
    let final_packets = pipeline.finish()?;
    let result = push_audio_packets(&replay, final_packets);
    if let Some(writer) = &mut diagnostics {
        if let Err(error) = writer.close() {
            eprintln!("Audio diagnostics: {error}");
        }
    }
    result
}

// The measured microphone delivery lag was approximately 23 ms relative
// to loopback. Allow additional endpoint and scheduler jitter without
// changing either stream's timestamp mapping.
const MICROPHONE_HOLDBACK: Duration = Duration::from_millis(60);

fn ffmpeg_check(code: i32, operation: &str) -> Result<(), String> {
    if code >= 0 {
        return Ok(());
    }
    let mut buffer = [0i8; 256];
    unsafe { ff::av_strerror(code, buffer.as_mut_ptr(), buffer.len()) };
    let detail = unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) }.to_string_lossy();
    Err(format!("{operation} failed ({code}): {detail}"))
}

fn copy_dxgi_frame(
    frame: DxgiDuplicationFrame<'_>,
    cursor: &mut super::cursor_compositor::CursorCompositor,
    destination: &ID3D11Texture2D,
    stats: &mut VideoStats,
    gpu_timer: &mut Option<super::gpu_copy_timing::GpuCopyTimer>,
) -> Result<i64, String> {
    let cursor_start = Instant::now();
    cursor
        .update_from_frame(&frame)
        .map_err(|error| format!("Cursor metadata update failed: {error}"))?;
    stats.cursor_metadata_ns = stats
        .cursor_metadata_ns
        .saturating_add(elapsed_ns(cursor_start));
    let context = frame.device_context();
    let (sample, measuring) = gpu_timer
        .as_mut()
        .map(|timer| unsafe { timer.begin(context) })
        .unwrap_or((None, false));
    if let Some(ns) = sample {
        stats.gpu_copy_samples += 1;
        stats.gpu_copy_ns = stats.gpu_copy_ns.saturating_add(ns);
    }
    let copy_start = Instant::now();
    unsafe {
        context.CopyResource(destination, frame.texture());
        if measuring {
            if let Some(timer) = gpu_timer {
                timer.end(context);
            }
        }
    }
    stats.copy_enqueue_ns = stats.copy_enqueue_ns.saturating_add(elapsed_ns(copy_start));
    Ok(frame.frame_info().LastPresentTime)
}

fn push_audio_packets(
    replay: &Arc<Mutex<ReplaySession>>,
    packets: Vec<TimedPacket<FfmpegPacket>>,
) -> Result<(), String> {
    if packets.is_empty() {
        return Ok(());
    }
    let lock_start = Instant::now();
    let locked = replay.lock();
    crate::runtime_health::lock_wait(crate::runtime_health::Loop::Audio, lock_start.elapsed());
    let mut session = locked.map_err(|_| "Replay buffer lock was poisoned".to_string())?;
    for packet in packets {
        if packet.stream_id != crate::replay::session::AUDIO_STREAM_ID {
            return Err(format!(
                "AAC encoder returned unexpected stream ID {}",
                packet.stream_id
            ));
        }
        session
            .buffer
            .push(packet)
            .map_err(|error| format!("Replay buffer rejected audio packet: {error:?}"))?;
    }
    Ok(())
}

fn audio_pipeline_config(
    settings: &AudioSettings,
    qpc_origin_us: u64,
    default_endpoint_id: Option<String>,
) -> Result<AudioPipelineConfig, String> {
    let mut playback_sources = Vec::with_capacity(settings.playback_devices.len());
    let mut warnings = Vec::new();
    let mut playback_ids = HashSet::with_capacity(settings.playback_devices.len());
    for (index, preference) in settings
        .playback_devices
        .iter()
        .filter(|preference| preference.enabled)
        .enumerate()
    {
        let device_id = if preference.device_id.is_empty() {
            default_endpoint_id.clone().unwrap_or_default()
        } else {
            preference.device_id.clone()
        };
        if !playback_ids.insert(device_id.clone()) {
            warnings.push("Duplicate playback endpoint skipped.".into());
            continue;
        }
        playback_sources.push(PlaybackAudioSource {
            endpoint: CaptureEndpoint {
                device_id,
                stream_id: 2 + u32::try_from(index)
                    .map_err(|_| "too many selected playback endpoints".to_string())?,
                kind: CaptureKind::PlaybackLoopback,
            },
            gain: preference.volume_percent.min(200) as f32 / 100.0,
            enabled: true,
        });
    }

    // Monitoring is owned by the independent preview service, never the recording mix.
    let monitoring_enabled = false;
    let microphone = (settings.microphone_device_id.is_some()
        || settings.fallback_microphone_device_id.is_some())
    .then(|| MicrophoneAudioSource {
        primary_device_id: settings.microphone_device_id.clone().unwrap_or_default(),
        fallback_device_id: settings
            .fallback_microphone_device_id
            .as_ref()
            .filter(|fallback| Some(*fallback) != settings.microphone_device_id.as_ref())
            .cloned(),
        gain: settings.microphone_volume_percent.min(200) as f32 / 100.0,
        fallback_gain: settings.fallback_microphone_volume_percent.min(200) as f32 / 100.0,
        enabled: true,
        monitor: monitoring_enabled,
    });
    let monitor_output_device_id = if monitoring_enabled {
        Some(match &settings.monitor_output_device_id {
            Some(device_id) => device_id.clone(),
            None => default_endpoint_id.ok_or_else(|| {
                "Windows default monitor output is unavailable. Select an active output device."
                    .to_string()
            })?,
        })
    } else {
        None
    };

    Ok(AudioPipelineConfig {
        qpc_origin_us,
        playback_sources,
        microphone,
        monitor_output_device_id,
        aac_bitrate: 192_000,
        warnings,
    })
}

#[cfg(test)]
mod audio_config_tests {
    use super::audio_pipeline_config;
    use crate::settings::{AudioSettings, PlaybackDeviceSetting};

    #[test]
    fn fallback_without_main_uses_its_own_gain() {
        let settings = AudioSettings {
            microphone_device_id: None,
            fallback_microphone_device_id: Some("fallback".into()),
            microphone_volume_percent: 25,
            fallback_microphone_volume_percent: 125,
            ..Default::default()
        };
        let config = audio_pipeline_config(&settings, 0, None).unwrap();
        let mic = config.microphone.unwrap();
        assert!(mic.primary_device_id.is_empty());
        assert_eq!(mic.fallback_device_id.as_deref(), Some("fallback"));
        assert_eq!(mic.gain, 0.25);
        assert_eq!(mic.fallback_gain, 1.25);
    }

    #[test]
    fn microphone_gain_is_only_applied_to_a_selected_endpoint() {
        for percent in [0, 50, 100, 150, 200] {
            let mut settings = AudioSettings {
                playback_devices: vec![],
                microphone_volume_percent: percent,
                ..AudioSettings::default()
            };
            assert!(
                audio_pipeline_config(&settings, 0, None)
                    .unwrap()
                    .microphone
                    .is_none()
            );
            settings.microphone_device_id = Some("capture-endpoint".into());
            let mic = audio_pipeline_config(&settings, 0, None)
                .unwrap()
                .microphone
                .unwrap();
            assert_eq!(mic.primary_device_id, "capture-endpoint");
            assert_eq!(mic.gain, percent as f32 / 100.0);
        }
    }

    #[test]
    fn routes_multiple_playback_devices_with_independent_volumes() {
        let settings = AudioSettings {
            playback_devices: vec![
                PlaybackDeviceSetting {
                    device_id: "render-a".into(),
                    enabled: true,
                    volume_percent: 50,
                },
                PlaybackDeviceSetting {
                    device_id: "render-b".into(),
                    enabled: true,
                    volume_percent: 175,
                },
            ],
            ..AudioSettings::default()
        };
        let config = audio_pipeline_config(&settings, 12_345, None).unwrap();
        assert_eq!(config.qpc_origin_us, 12_345);
        assert_eq!(config.playback_sources.len(), 2);
        assert_eq!(config.playback_sources[0].endpoint.device_id, "render-a");
        assert_eq!(config.playback_sources[0].gain, 0.5);
        assert_eq!(config.playback_sources[1].endpoint.device_id, "render-b");
        assert_eq!(config.playback_sources[1].gain, 1.75);
    }

    #[test]
    fn routes_microphone_fallback_and_monitor_output_from_preferences() {
        let settings = AudioSettings {
            playback_devices: vec![],
            microphone_device_id: Some("mic-primary".into()),
            fallback_microphone_device_id: Some("mic-fallback".into()),
            microphone_volume_percent: 80,
            fallback_microphone_volume_percent: 40,
            monitoring_enabled: true,
            monitor_output_device_id: Some("render-monitor".into()),
        };
        let config = audio_pipeline_config(&settings, 9, None).unwrap();
        assert!(config.playback_sources.is_empty());
        let microphone = config.microphone.unwrap();
        assert_eq!(microphone.primary_device_id, "mic-primary");
        assert_eq!(
            microphone.fallback_device_id.as_deref(),
            Some("mic-fallback")
        );
        assert_eq!(microphone.gain, 0.8);
        assert_eq!(microphone.fallback_gain, 0.4);
        assert!(!microphone.monitor);
        assert!(config.monitor_output_device_id.is_none());
    }

    #[test]
    fn default_playback_is_resolved_and_duplicate_routes_fail_clearly() {
        let settings = AudioSettings::default();
        let config = audio_pipeline_config(&settings, 0, Some("render-default".into())).unwrap();
        assert_eq!(
            config.playback_sources[0].endpoint.device_id,
            "render-default"
        );

        let duplicate = AudioSettings {
            playback_devices: vec![
                PlaybackDeviceSetting::default(),
                PlaybackDeviceSetting {
                    device_id: "render-default".into(),
                    enabled: true,
                    volume_percent: 100,
                },
            ],
            ..AudioSettings::default()
        };
        let config = audio_pipeline_config(&duplicate, 0, Some("render-default".into())).unwrap();
        assert_eq!(config.playback_sources.len(), 1);
        assert!(!config.warnings.is_empty());
    }
}

fn capture_loop(
    stop: Arc<AtomicBool>,
    replay: Arc<Mutex<ReplaySession>>,
    bitrate: i64,
    resolution: CaptureResolution,
    frame_rate: u32,
    audio_settings: AudioSettings,
    nvenc_preset: NvencPreset,
    display_id: Option<String>,
    status: Arc<Mutex<String>>,
    shared_video_stats: Arc<Mutex<VideoStats>>,
) -> Result<(), String> {
    unsafe {
        if !(crate::settings::MIN_FRAME_RATE..=crate::settings::MAX_FRAME_RATE)
            .contains(&frame_rate)
        {
            return Err(format!("Unsupported capture frame rate: {frame_rate} FPS"));
        }
        let (monitor, display, fallback) = crate::displays::resolve(display_id.as_deref())?;
        if fallback {
            if let Ok(mut value) = status.lock() {
                *value = format!(
                    "Selected display unavailable. Using primary display {}.",
                    display.name
                );
            }
        }
        let mut duplication =
            DxgiDuplicationApi::new_options(monitor, &[DxgiDuplicationFormat::Bgra8])
                .map_err(|error| error.to_string())?;
        let width = duplication.width();
        let height = duplication.height();
        let (output_width, output_height) = resolution.output_dimensions(width, height)?;
        let interval = frame_interval(frame_rate);
        let acquire_timeout_ms = 1_000u32.div_ceil(frame_rate).max(1);

        let first = loop {
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            match duplication.acquire_next_frame(1000) {
                Ok(frame) if frame.frame_info().LastPresentTime > 0 => break frame,
                Ok(_frame) => continue,
                Err(DxgiError::Timeout) => continue,
                Err(error) => return Err(format!("DXGI startup failed: {error}")),
            }
        };

        let mut qpc_frequency = 0i64;
        QueryPerformanceFrequency(&mut qpc_frequency)
            .map_err(|error| format!("QueryPerformanceFrequency failed: {error}"))?;
        let qpc_clock = QpcClock::new(qpc_frequency as u64).map_err(str::to_string)?;
        let qpc_origin_us = qpc_clock
            .to_microseconds(first.frame_info().LastPresentTime)
            .map_err(str::to_string)?;
        let mut gpu_timer = super::gpu_copy_timing::GpuCopyTimer::new(first.device());
        let device = first.device().clone();
        let immediate = first.device_context().clone();
        let capture_context = first.device_context().clone();
        let device_ref = ff::av_hwdevice_ctx_alloc(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA);
        if device_ref.is_null() {
            return Err("FFmpeg could not allocate a D3D11VA device context".into());
        }
        let device_ctx = (*device_ref).data.cast::<ff::AVHWDeviceContext>();
        let d3d_ctx = (*device_ctx).hwctx.cast::<ff::AVD3D11VADeviceContext>();
        (*d3d_ctx).device = device.as_raw().cast();
        (*d3d_ctx).device_context = immediate.as_raw().cast();
        // FFmpeg's D3D11VA context owns these COM references until its buffer is freed.
        std::mem::forget(device);
        std::mem::forget(immediate);
        if let Err(error) = ffmpeg_check(ff::av_hwdevice_ctx_init(device_ref), "D3D11VA init") {
            ff::av_buffer_unref(&mut (device_ref as *mut _));
            return Err(error);
        }

        let frames_ref = ff::av_hwframe_ctx_alloc(device_ref);
        if frames_ref.is_null() {
            ff::av_buffer_unref(&mut (device_ref as *mut _));
            return Err("FFmpeg could not allocate a D3D11 frame pool".into());
        }
        let frames = (*frames_ref).data.cast::<ff::AVHWFramesContext>();
        (*frames).format = ff::AVPixelFormat::AV_PIX_FMT_D3D11;
        (*frames).sw_format = ff::AVPixelFormat::AV_PIX_FMT_BGRA;
        (*frames).width = output_width as i32;
        (*frames).height = output_height as i32;
        (*frames).initial_pool_size = 8;
        if let Err(error) =
            ffmpeg_check(ff::av_hwframe_ctx_init(frames_ref), "D3D11 frame pool init")
        {
            ff::av_buffer_unref(&mut (frames_ref as *mut _));
            ff::av_buffer_unref(&mut (device_ref as *mut _));
            return Err(error);
        }

        let mut cursor = match super::cursor_compositor::CursorCompositor::new(
            first.device(),
            first.device_context(),
            width,
            height,
            output_width,
            output_height,
        ) {
            Ok(cursor) => cursor,
            Err(error) => {
                ff::av_buffer_unref(&mut (frames_ref as *mut _));
                ff::av_buffer_unref(&mut (device_ref as *mut _));
                return Err(format!("Cursor compositor init failed: {error}"));
            }
        };
        let mut latest_desc = D3D11_TEXTURE2D_DESC::default();
        first.texture().GetDesc(&mut latest_desc);
        latest_desc.Usage = D3D11_USAGE_DEFAULT;
        // CursorCompositor creates an SRV for this owned desktop texture.
        // It remains GPU-only; the bind flag enables shader reads without a CPU copy.
        latest_desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
        latest_desc.CPUAccessFlags = 0;
        latest_desc.MiscFlags = 0;
        let mut latest_texture = None;
        first
            .device()
            .CreateTexture2D(&latest_desc, None, Some(&mut latest_texture))
            .map_err(|error| format!("Could not create owned DXGI staging texture: {error}"))?;
        let latest_texture =
            latest_texture.ok_or("D3D11 did not create the owned DXGI staging texture")?;
        let mut video_stats = VideoStats::new(frame_rate);
        let mut latest_frame_qpc = copy_dxgi_frame(
            first,
            &mut cursor,
            &latest_texture,
            &mut video_stats,
            &mut gpu_timer,
        )?;
        video_stats.acquired(latest_frame_qpc);
        video_stats.copied_frames = 1;

        let codec_name = CString::new("h264_nvenc").unwrap();
        let codec = ff::avcodec_find_encoder_by_name(codec_name.as_ptr());
        if codec.is_null() {
            ff::av_buffer_unref(&mut (frames_ref as *mut _));
            ff::av_buffer_unref(&mut (device_ref as *mut _));
            return Err("h264_nvenc is unavailable in the configured FFmpeg build".into());
        }
        let codec_ctx = ff::avcodec_alloc_context3(codec);
        if codec_ctx.is_null() {
            ff::av_buffer_unref(&mut (frames_ref as *mut _));
            ff::av_buffer_unref(&mut (device_ref as *mut _));
            return Err("Could not allocate NVENC context".into());
        }
        (*codec_ctx).width = output_width as i32;
        (*codec_ctx).height = output_height as i32;
        (*codec_ctx).pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_D3D11;
        (*codec_ctx).time_base = ff::AVRational {
            num: 1,
            den: frame_rate as i32,
        };
        (*codec_ctx).framerate = ff::AVRational {
            num: frame_rate as i32,
            den: 1,
        };
        (*codec_ctx).bit_rate = bitrate.max(1_000_000);
        (*codec_ctx).rc_max_rate = (*codec_ctx).bit_rate;
        (*codec_ctx).gop_size = frame_rate as i32;
        (*codec_ctx).max_b_frames = 0;
        (*codec_ctx).hw_frames_ctx = ff::av_buffer_ref(frames_ref);
        let mut options: *mut ff::AVDictionary = ptr::null_mut();
        for (key, value) in [
            ("preset", nvenc_preset.ffmpeg_value()),
            ("tune", "hq"),
            ("rc", "cbr"),
            ("zerolatency", "1"),
            ("forced-idr", "1"),
        ] {
            let key = CString::new(key).unwrap();
            let value = CString::new(value).unwrap();
            if let Err(error) = ffmpeg_check(
                ff::av_dict_set(&mut options, key.as_ptr(), value.as_ptr(), 0),
                "NVENC option",
            ) {
                ff::av_dict_free(&mut options);
                ff::avcodec_free_context(&mut (codec_ctx as *mut _));
                ff::av_buffer_unref(&mut (frames_ref as *mut _));
                ff::av_buffer_unref(&mut (device_ref as *mut _));
                return Err(error);
            }
        }
        let opened = ff::avcodec_open2(codec_ctx, codec, &mut options);
        let unused_options = ff::av_dict_count(options);
        ff::av_dict_free(&mut options);
        if opened >= 0 && unused_options != 0 {
            ff::avcodec_free_context(&mut (codec_ctx as *mut _));
            ff::av_buffer_unref(&mut (frames_ref as *mut _));
            ff::av_buffer_unref(&mut (device_ref as *mut _));
            return Err("NVENC did not accept all requested encoder options".into());
        }
        if let Err(error) = ffmpeg_check(opened, "NVENC open") {
            ff::avcodec_free_context(&mut (codec_ctx as *mut _));
            ff::av_buffer_unref(&mut (frames_ref as *mut _));
            ff::av_buffer_unref(&mut (device_ref as *mut _));
            return Err(format!(
                "NVENC rejected the requested {}×{} output at {} FPS: {error}",
                output_width, output_height, frame_rate
            ));
        }

        if let Ok(mut value) = status.lock() {
            *value = format!(
                "DXGI + NVENC initialized · output {output_width}×{output_height} · {frame_rate} FPS · waiting for first encoded frame"
            );
        }
        let codec_parameters = CodecParameters::from_context(codec_ctx)?;
        let session_id = SessionId::new();
        {
            let mut session = replay
                .lock()
                .map_err(|_| "Replay session lock was poisoned".to_string())?;
            session.begin_recording(session_id.clone());
            session.video_codec_parameters = Some(codec_parameters);
            session.video_time_base = Some((*codec_ctx).time_base);
        }

        let packet = ff::av_packet_alloc();
        if packet.is_null() {
            ff::avcodec_free_context(&mut (codec_ctx as *mut _));
            ff::av_buffer_unref(&mut (frames_ref as *mut _));
            ff::av_buffer_unref(&mut (device_ref as *mut _));
            return Err("Could not allocate an FFmpeg packet".into());
        }

        // Start WASAPI only after DXGI/NVENC initialization. The audio worker
        // must not fill its bounded queue while the video encoder is starting.
        let needs_default_endpoint = audio_settings
            .playback_devices
            .iter()
            .any(|device| device.device_id.is_empty())
            || (audio_settings.monitoring_enabled
                && audio_settings.microphone_device_id.is_some()
                && audio_settings.monitor_output_device_id.is_none());
        let default_endpoint_id = if needs_default_endpoint {
            default_playback_endpoint()
                .ok()
                .map(|endpoint| endpoint.device_id)
        } else {
            None
        };
        let audio_config =
            audio_pipeline_config(&audio_settings, qpc_origin_us, default_endpoint_id)?;

        // Audio's first mixer window must use the same elapsed-QPC position as
        // the first video frame. Starting the mixer at zero here loses audio
        // whenever D3D11/NVENC initialization took time after the DXGI origin.
        let (audio_worker, audio_codec_parameters, audio_time_base) = AudioWorker::start(
            Arc::clone(&replay),
            audio_config,
            session_id,
            qpc_frequency as u64,
            Arc::clone(&status),
            format!("{width}×{height}"),
            Arc::clone(&shared_video_stats),
        )?;
        {
            let mut session = replay
                .lock()
                .map_err(|_| "Replay session lock was poisoned".to_string())?;
            session.audio_codec_parameters = Some(audio_codec_parameters);
            session.audio_time_base = Some(audio_time_base);
        }

        // PTS follows elapsed monotonic time, not the number of DXGI updates.
        // Desktop Duplication is change-driven, so frame-count timestamps would
        // compress every interval in which the desktop remained unchanged.
        let capture_epoch = Instant::now();
        video_stats.encoder = Some(EncoderSettings {
            preset: nvenc_preset.ffmpeg_value(),
            tune: "hq",
            rate_control: "cbr",
            target_bps: (*codec_ctx).bit_rate,
            max_bps: (*codec_ctx).rc_max_rate,
            buffer_bits: (*codec_ctx).rc_buffer_size,
            width: (*codec_ctx).width,
            height: (*codec_ctx).height,
            input_format: "d3d11/bgra",
            effective_preset_id: encoder_option_id(codec_ctx, c"preset"),
            effective_rc_id: encoder_option_id(codec_ctx, c"rc"),
        });
        let mut last_video_report = Instant::now();
        let mut previous_video_stats = VideoStats::new(frame_rate);
        let mut last_pts = -1i64;
        // Audio mixing and AAC encoding now run on AudioWorker at an independent
        // 20 ms cadence; the video thread never waits for audio processing.
        // DXGI only emits changed frames, so a frame-count GOP can span many
        // seconds on a mostly static desktop. Force an IDR at least once per
        // elapsed second so replay snapshots can start near their time boundary.
        let mut next_keyframe_pts = 0i64;
        let mut next_frame = capture_epoch;
        let mut next_static_refresh = capture_epoch + Duration::from_secs(1);
        // The initial DXGI frame is already copied into the owned texture.
        let mut frame_pending = true;
        let mut frame_timestamp_from_wall = false;
        let result = 'capture: loop {
            if last_video_report.elapsed() >= Duration::from_secs(1) {
                crate::runtime_health::progress(crate::runtime_health::Loop::Capture);
                video_stats.elapsed_us = capture_epoch
                    .elapsed()
                    .as_micros()
                    .min(u128::from(u64::MAX)) as u64;
                video_stats.interval = Some(video_stats.interval_since(&previous_video_stats));
                let (handles, working_set) = process_resources();
                video_stats.process_handles = handles;
                video_stats.process_working_set_bytes = working_set;
                previous_video_stats = video_stats;
                if let Ok(mut shared) = shared_video_stats.lock() {
                    *shared = video_stats;
                }
                last_video_report = Instant::now();
            }
            if stop.load(Ordering::Acquire) {
                break Ok(());
            }
            if let Err(error) = audio_worker.check_error() {
                break Err(error);
            }
            // Acquire at the encode deadline. DXGI coalesces desktop updates
            // while we wait, avoiding copies of images replaced before use.
            // A stop can be delayed by at most one frame interval.
            let now = Instant::now();
            if now < next_frame {
                thread::sleep(next_frame - now);
                continue;
            }
            let acquire_start = Instant::now();
            let timeout = acquisition_timeout_ms(
                acquire_start,
                next_frame,
                frame_pending,
                acquire_timeout_ms,
            );
            video_stats.acquisition_calls += 1;
            let acquired = duplication.acquire_next_frame(timeout);
            video_stats.acquire_wait_ns = video_stats
                .acquire_wait_ns
                .saturating_add(elapsed_ns(acquire_start));
            match acquired {
                Ok(frame) => {
                    video_stats.acquired(frame.frame_info().LastPresentTime);
                    if frame_pending {
                        video_stats.replaced_pending_frames += 1;
                    }
                    // Copy each update into our own GPU texture before releasing
                    // the DXGI lease. Only then may we acquire the next update.
                    latest_frame_qpc = match copy_dxgi_frame(
                        frame,
                        &mut cursor,
                        &latest_texture,
                        &mut video_stats,
                        &mut gpu_timer,
                    ) {
                        Ok(qpc) => qpc,
                        Err(error) => break 'capture Err(error),
                    };
                    video_stats.copied_frames += 1;
                    frame_pending = true;
                    frame_timestamp_from_wall = false;
                }
                Err(DxgiError::Timeout) => {
                    video_stats.acquisition_timeouts += 1;
                }
                Err(error) => break Err(format!("DXGI capture failed: {error}")),
            }

            let now = Instant::now();
            if !frame_pending && static_refresh_due(now, &mut next_static_refresh) {
                // Re-submit the last owned desktop image once per second so
                // static menus/desktops retain a continuous A/V replay timeline.
                frame_pending = true;
                frame_timestamp_from_wall = true;
                video_stats.static_refresh_frames += 1;
            }
            if !frame_pending {
                continue;
            }
            if !frame_slot_due(now, &mut next_frame, interval) {
                continue;
            }
            frame_pending = false;

            let compose_start = Instant::now();
            let composited = match cursor.compose_texture(&latest_texture) {
                Ok(texture) => texture,
                Err(error) => break Err(format!("Cursor composition failed: {error}")),
            };
            video_stats.cursor_composition_ns = video_stats
                .cursor_composition_ns
                .saturating_add(elapsed_ns(compose_start));
            let hwframe = ff::av_frame_alloc();
            if hwframe.is_null() {
                break Err("Could not allocate an NVENC frame".into());
            }
            let allocated = ff::av_hwframe_get_buffer(frames_ref, hwframe, 0);
            if let Err(error) = ffmpeg_check(allocated, "D3D11 frame allocation") {
                ff::av_frame_free(&mut (hwframe as *mut _));
                break Err(error);
            }
            let dst_ptr: *mut std::ffi::c_void = (*hwframe).data[0].cast();
            let Some(dst) = ID3D11Texture2D::from_raw_borrowed(&dst_ptr) else {
                ff::av_frame_free(&mut (hwframe as *mut _));
                break Err("FFmpeg returned a null D3D11 frame texture".into());
            };
            let dst_resource: ID3D11Resource = match dst.cast() {
                Ok(resource) => resource,
                Err(error) => {
                    ff::av_frame_free(&mut (hwframe as *mut _));
                    break Err(format!(
                        "Could not access NVENC destination texture: {error}"
                    ));
                }
            };
            let src_resource: ID3D11Resource = match composited.cast() {
                Ok(resource) => resource,
                Err(error) => {
                    ff::av_frame_free(&mut (hwframe as *mut _));
                    break Err(format!("Could not access composed source texture: {error}"));
                }
            };
            capture_context.CopySubresourceRegion(
                &dst_resource,
                (*hwframe).data[1] as usize as u32,
                0,
                0,
                0,
                &src_resource,
                0,
                None,
            );
            video_stats.compose_and_copy_enqueue_ns = video_stats
                .compose_and_copy_enqueue_ns
                .saturating_add(elapsed_ns(compose_start));
            let frame_qpc_us = if frame_timestamp_from_wall || latest_frame_qpc <= 0 {
                qpc_origin_us
                    .saturating_add(now.saturating_duration_since(capture_epoch).as_micros() as u64)
            } else {
                qpc_clock
                    .to_microseconds(latest_frame_qpc)
                    .unwrap_or(qpc_origin_us)
            };
            frame_timestamp_from_wall = false;
            let elapsed_us = frame_qpc_us.saturating_sub(qpc_origin_us);
            let elapsed_pts = elapsed_to_pts(Duration::from_micros(elapsed_us), frame_rate);
            let pts = elapsed_pts.max(last_pts.saturating_add(1));
            (*hwframe).pts = pts;
            if pts >= next_keyframe_pts {
                (*hwframe).pict_type = ff::AVPictureType::AV_PICTURE_TYPE_I;
                next_keyframe_pts = pts.saturating_add(frame_rate as i64);
            }
            let submit_start = Instant::now();
            let sent = ff::avcodec_send_frame(codec_ctx, hwframe);
            video_stats.submit_ns = video_stats
                .submit_ns
                .saturating_add(elapsed_ns(submit_start));
            ff::av_frame_free(&mut (hwframe as *mut _));
            if let Err(error) = ffmpeg_check(sent, "NVENC submit") {
                break Err(error);
            }
            video_stats.submitted_frames += 1;
            if let Ok(mut value) = status.lock() {
                if !value.starts_with("Capture active") {
                    *value = format!(
                        "Capture active · {output_width}×{output_height} · {frame_rate} FPS · NVENC"
                    );
                }
            }
            last_pts = pts;

            loop {
                let receive_start = Instant::now();
                let received = ff::avcodec_receive_packet(codec_ctx, packet);
                video_stats.receive_ns = video_stats
                    .receive_ns
                    .saturating_add(elapsed_ns(receive_start));
                if received == ff::AVERROR(ff::EAGAIN) || received == ff::AVERROR_EOF {
                    break;
                }
                if let Err(error) = ffmpeg_check(received, "NVENC receive") {
                    break 'capture Err(error);
                }
                let owned = match FfmpegPacket::clone_from(packet) {
                    Ok(owned) => owned,
                    Err(error) => {
                        ff::av_packet_unref(packet);
                        break 'capture Err(error);
                    }
                };
                let buffered = match owned.into_buffer_packet((*codec_ctx).time_base) {
                    Ok(buffered) => buffered,
                    Err(error) => {
                        ff::av_packet_unref(packet);
                        break 'capture Err(error);
                    }
                };
                video_stats.encoded(buffered.pts_us);
                let lock_start = Instant::now();
                let session = replay.lock();
                crate::runtime_health::lock_wait(
                    crate::runtime_health::Loop::Capture,
                    lock_start.elapsed(),
                );
                video_stats.replay_lock_wait_ns = video_stats
                    .replay_lock_wait_ns
                    .saturating_add(elapsed_ns(lock_start));
                let pushed = session
                    .map_err(|_| "Replay buffer lock was poisoned".to_string())
                    .and_then(|mut session| {
                        session
                            .buffer
                            .push(TimedPacket {
                                stream_id: VIDEO_STREAM_ID,
                                pts_us: buffered.pts_us,
                                duration_us: if buffered.duration_us > 0 {
                                    buffered.duration_us
                                } else {
                                    nominal_frame_duration_us(frame_rate)
                                },
                                is_video_keyframe: buffered.is_keyframe,
                                size_bytes: buffered.size_bytes,
                                payload: buffered.payload,
                            })
                            .map_err(|error| {
                                format!("Replay buffer rejected video packet: {error:?}")
                            })
                    });
                ff::av_packet_unref(packet);
                if let Err(error) = pushed {
                    break 'capture Err(error);
                }
            }
        };

        let _ = ff::avcodec_send_frame(codec_ctx, ptr::null());
        loop {
            let received = ff::avcodec_receive_packet(codec_ctx, packet);
            if received < 0 {
                break;
            }
            if let Ok(owned) = FfmpegPacket::clone_from(packet) {
                if let Ok(buffered) = owned.into_buffer_packet((*codec_ctx).time_base) {
                    video_stats.encoded(buffered.pts_us);
                    let lock_start = Instant::now();
                    let locked = replay.lock();
                    crate::runtime_health::lock_wait(
                        crate::runtime_health::Loop::Capture,
                        lock_start.elapsed(),
                    );
                    if let Ok(mut session) = locked {
                        let _ = session.buffer.push(TimedPacket {
                            stream_id: VIDEO_STREAM_ID,
                            pts_us: buffered.pts_us,
                            duration_us: if buffered.duration_us > 0 {
                                buffered.duration_us
                            } else {
                                nominal_frame_duration_us(frame_rate)
                            },
                            is_video_keyframe: buffered.is_keyframe,
                            size_bytes: buffered.size_bytes,
                            payload: buffered.payload,
                        });
                    }
                }
            }
            ff::av_packet_unref(packet);
        }
        video_stats.elapsed_us = capture_epoch
            .elapsed()
            .as_micros()
            .min(u128::from(u64::MAX)) as u64;
        if let Ok(mut shared) = shared_video_stats.lock() {
            *shared = video_stats;
        }
        let audio_finish = audio_worker.stop();
        ff::av_packet_free(&mut (packet as *mut _));
        ff::avcodec_free_context(&mut (codec_ctx as *mut _));
        ff::av_buffer_unref(&mut (frames_ref as *mut _));
        ff::av_buffer_unref(&mut (device_ref as *mut _));
        match (result, audio_finish) {
            (Err(error), _) => Err(error),
            (Ok(()), Err(error)) => Err(format!("Audio shutdown failed: {error}")),
            (Ok(()), Ok(())) => Ok(()),
        }
    }
}
