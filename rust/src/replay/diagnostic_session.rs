//! Session-scoped JSONL diagnostics for the clippings 1.0 recorder.
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use super::audio_diagnostics::{
    CaptureDiagnostics, LatePacketStats, MixSignalDiagnostics, StreamAudioDiagnostics,
};
use super::audio_microphone::MicrophoneDiagnostics;
use super::audio_microphone::{FALLBACK_STREAM_ID, PRIMARY_STREAM_ID};
use super::audio_pipeline::AudioPipelineConfig;
use super::paths::PathPolicy;
use super::video_diagnostics::VideoStats;

const QUEUE_CAPACITY: usize = 8;
static SESSION_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SessionId(String);

impl SessionId {
    pub fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let sequence = SESSION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        Self(format!("{nanos}-{}-{sequence}", std::process::id()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn clip_filename(&self, unix_seconds: u64) -> String {
        format!("clip-{}-{unix_seconds}.mp4", self.0)
    }

    fn diagnostic_filename(&self) -> String {
        format!("session-{}.jsonl", self.0)
    }
}

pub fn clip_directory() -> Result<PathBuf, String> {
    Ok(PathPolicy::load_saved()?.clip_directory().to_path_buf())
}

#[derive(Clone, Debug)]
pub struct StreamIdentity {
    kind: &'static str,
    device_id: String,
}

pub fn stream_identities(config: &AudioPipelineConfig) -> BTreeMap<u32, StreamIdentity> {
    let mut identities = BTreeMap::new();
    for source in &config.playback_sources {
        identities.insert(
            source.endpoint.stream_id,
            StreamIdentity {
                kind: "playback",
                device_id: source.endpoint.device_id.clone(),
            },
        );
    }
    if let Some(mic) = &config.microphone {
        identities.insert(
            PRIMARY_STREAM_ID,
            StreamIdentity {
                kind: "microphone_primary",
                device_id: mic.primary_device_id.clone(),
            },
        );
        if let Some(device_id) = &mic.fallback_device_id {
            identities.insert(
                FALLBACK_STREAM_ID,
                StreamIdentity {
                    kind: "microphone_fallback",
                    device_id: device_id.clone(),
                },
            );
        }
    }
    identities
}

struct Snapshot {
    microphone_trace: Vec<super::audio_trace::MicTraceWindow>,
    recording_pts_us: u64,
    streams: Vec<StreamAudioDiagnostics>,
    dropped_snapshots: u64,
    video: Option<VideoStats>,
    microphone: Option<MicrophoneDiagnostics>,
    mix_signal: Option<MixSignalDiagnostics>,
}

#[derive(Serialize)]
struct JsonStream<'a> {
    stream_id: u32,
    kind: &'a str,
    device_id: Option<&'a str>,
    capture: CaptureDiagnostics,
    late: LatePacketStats,
}

#[derive(Serialize)]
struct JsonSnapshot<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    microphone_trace: Option<&'a [super::audio_trace::MicTraceWindow]>,
    schema_version: u32,
    session_id: &'a SessionId,
    recording_pts_us: u64,
    dropped_snapshots: u64,
    streams: Vec<JsonStream<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    video: Option<VideoStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    microphone: Option<&'a MicrophoneDiagnostics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mix_signal: Option<MixSignalDiagnostics>,
}

fn write_snapshot(
    output: &mut impl Write,
    session_id: &SessionId,
    identities: &BTreeMap<u32, StreamIdentity>,
    snapshot: &Snapshot,
    video: Option<VideoStats>,
) -> Result<(), String> {
    let streams = snapshot
        .streams
        .iter()
        .map(|stream| {
            let identity = identities.get(&stream.stream_id);
            JsonStream {
                stream_id: stream.stream_id,
                kind: identity.map_or("unknown", |i| i.kind),
                device_id: identity.map(|i| i.device_id.as_str()),
                capture: stream.capture,
                late: stream.late,
            }
        })
        .collect();
    let record = JsonSnapshot {
        microphone_trace: (!snapshot.microphone_trace.is_empty())
            .then_some(snapshot.microphone_trace.as_slice()),
        schema_version: 1,
        session_id,
        recording_pts_us: snapshot.recording_pts_us,
        dropped_snapshots: snapshot.dropped_snapshots,
        streams,
        video,
        microphone: snapshot.microphone.as_ref(),
        mix_signal: snapshot.mix_signal,
    };
    serde_json::to_writer(&mut *output, &record).map_err(|e| e.to_string())?;
    output.write_all(b"\n").map_err(|e| e.to_string())
}

/// The producer only uses try_send. File operations and serialization run on
/// the writer thread. Closing drains accepted snapshots and syncs the file.
pub struct DiagnosticWriter {
    microphone_trace: Vec<super::audio_trace::MicTraceWindow>,
    sender: Option<SyncSender<Snapshot>>,
    thread: Option<JoinHandle<Result<(), String>>>,
    failure: Arc<Mutex<Option<String>>>,
    dropped: u64,
    video_stats: Option<Arc<Mutex<VideoStats>>>,
    microphone: Option<MicrophoneDiagnostics>,
    mix_signal: Option<MixSignalDiagnostics>,
}

impl DiagnosticWriter {
    pub fn start(
        session_id: SessionId,
        identities: BTreeMap<u32, StreamIdentity>,
    ) -> Result<Self, String> {
        let paths = PathPolicy::load_saved()?;
        Self::start_at(&paths.diagnostics_directory(), session_id, identities)
    }

    fn start_at(
        directory: &Path,
        session_id: SessionId,
        identities: BTreeMap<u32, StreamIdentity>,
    ) -> Result<Self, String> {
        let directory = directory.to_path_buf();
        let path = directory.join(session_id.diagnostic_filename());
        let (sender, receiver) = mpsc::sync_channel::<Snapshot>(QUEUE_CAPACITY);
        let failure = Arc::new(Mutex::new(None));
        let thread_failure = Arc::clone(&failure);
        let thread = thread::Builder::new()
            .name("clippings-audio-diagnostics".into())
            .spawn(move || {
                let result = (|| -> Result<(), String> {
                    fs::create_dir_all(&directory)
                        .map_err(|e| format!("create diagnostics directory: {e}"))?;
                    let file: File = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&path)
                        .map_err(|e| format!("open {}: {e}", path.display()))?;
                    let mut output = BufWriter::new(file);
                    for snapshot in receiver {
                        write_snapshot(
                            &mut output,
                            &session_id,
                            &identities,
                            &snapshot,
                            snapshot.video,
                        )?;
                        output
                            .flush()
                            .map_err(|e| format!("flush diagnostics: {e}"))?;
                    }
                    output
                        .flush()
                        .map_err(|e| format!("flush diagnostics: {e}"))?;
                    output
                        .get_ref()
                        .sync_all()
                        .map_err(|e| format!("sync diagnostics: {e}"))
                })();
                if let Err(error) = &result {
                    *thread_failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.clone());
                }
                result
            })
            .map_err(|e| format!("start diagnostic writer: {e}"))?;
        Ok(Self {
            microphone_trace: Vec::new(),
            sender: Some(sender),
            thread: Some(thread),
            failure,
            dropped: 0,
            video_stats: None,
            microphone: None,
            mix_signal: None,
        })
    }

    pub fn submit(&mut self, recording_pts_us: u64, streams: Vec<StreamAudioDiagnostics>) {
        let snapshot = Snapshot {
            microphone_trace: std::mem::take(&mut self.microphone_trace),
            recording_pts_us,
            streams,
            dropped_snapshots: self.dropped,
            video: self
                .video_stats
                .as_ref()
                .and_then(|stats| stats.lock().ok().map(|s| *s)),
            microphone: self.microphone.clone(),
            mix_signal: self.mix_signal,
        };
        if let Some(sender) = &self.sender {
            match sender.try_send(snapshot) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                    self.dropped += 1
                }
            }
        }
    }

    pub fn set_video_stats(&mut self, stats: Arc<Mutex<VideoStats>>) {
        self.video_stats = Some(stats);
    }

    pub fn set_microphone_trace(&mut self, trace: Vec<super::audio_trace::MicTraceWindow>) {
        self.microphone_trace = trace;
    }

    pub fn set_mix_signal(&mut self, stats: MixSignalDiagnostics) {
        self.mix_signal = Some(stats);
    }

    pub fn set_microphone_stats(&mut self, stats: Option<MicrophoneDiagnostics>) {
        self.microphone = stats;
    }

    pub fn failure(&self) -> Option<String> {
        self.failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn close(&mut self) -> Result<(), String> {
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| "diagnostic writer panicked".to_string())??;
        }
        Ok(())
    }
}

impl Drop for DiagnosticWriter {
    fn drop(&mut self) {
        if let Err(error) = self.close() {
            eprintln!("Audio diagnostics: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn identities() -> BTreeMap<u32, StreamIdentity> {
        BTreeMap::from([
            (
                2,
                StreamIdentity {
                    kind: "playback",
                    device_id: "render\\device".into(),
                },
            ),
            (
                PRIMARY_STREAM_ID,
                StreamIdentity {
                    kind: "microphone_primary",
                    device_id: "mic".into(),
                },
            ),
        ])
    }

    fn streams() -> Vec<StreamAudioDiagnostics> {
        vec![
            StreamAudioDiagnostics {
                stream_id: 2,
                capture: CaptureDiagnostics {
                    packets: 12,
                    frames: 5760,
                    gaps: 2,
                    ..CaptureDiagnostics::default()
                },
                late: LatePacketStats {
                    packets: 1,
                    frames: 32,
                },
            },
            StreamAudioDiagnostics {
                stream_id: PRIMARY_STREAM_ID,
                ..StreamAudioDiagnostics::default()
            },
        ]
    }

    #[test]
    fn serializes_individual_streams_and_relative_time() {
        let id = SessionId::new();
        let snapshot = Snapshot {
            microphone_trace: Vec::new(),
            recording_pts_us: 1_250_000,
            streams: streams(),
            dropped_snapshots: 3,
            video: None,
            microphone: None,
            mix_signal: None,
        };
        let mut bytes = Vec::new();
        write_snapshot(&mut bytes, &id, &identities(), &snapshot, snapshot.video).unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["session_id"], id.as_str());
        assert_eq!(value["recording_pts_us"], 1_250_000);
        assert_eq!(value["dropped_snapshots"], 3);
        assert_eq!(value["streams"][0]["device_id"], "render\\device");
        assert_eq!(value["streams"][0]["capture"]["gaps"], 2);
        assert_eq!(value["streams"][0]["late"]["frames"], 32);
        assert_eq!(value["streams"][1]["kind"], "microphone_primary");
    }

    #[test]
    fn serializes_microphone_placement_and_combined_aac_timestamps() {
        use super::super::audio_mixer::{PacketPlacement, RenderedSpan};
        use super::super::audio_trace::{MicPacketTrace, MicTraceWindow};
        let snapshot = Snapshot {
            recording_pts_us: 20_000,
            streams: streams(),
            dropped_snapshots: 0,
            video: None,
            microphone: None,
            mix_signal: None,
            microphone_trace: vec![MicTraceWindow {
                pts_us: 20_000,
                frames: 960,
                packets: vec![MicPacketTrace {
                    stream_id: PRIMARY_STREAM_ID,
                    device_frame_position: 480,
                    qpc_timestamp_hns: 100_000,
                    frame_count: 480,
                    capture_read_qpc_us: 30_000,
                    mixer_received_qpc_us: Some(31_000),
                    timestamp_error: false,
                    discontinuity: false,
                    placement: Some(PacketPlacement {
                        anchor_device_frame: 0,
                        anchor_output_frame: 0,
                        start_frame: 480,
                        rendered_until_frame: 960,
                        duplicate_frames: 0,
                        late_frames: 480,
                        queued_frames: 0,
                    }),
                    error: None,
                }],
                primary_spans: vec![RenderedSpan {
                    device_frame_position: 960,
                    first_device_frame: 960,
                    first_output_frame: 960,
                    frames: 480,
                }],
                fallback_spans: vec![],
                aac_packets: vec![(20_000, 21_333)],
            }],
        };
        let mut bytes = Vec::new();
        write_snapshot(
            &mut bytes,
            &SessionId::new(),
            &identities(),
            &snapshot,
            None,
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value["microphone_trace"][0]["packets"][0]["placement"]["late_frames"],
            480
        );
        assert_eq!(
            value["microphone_trace"][0]["primary_spans"][0]["frames"],
            480
        );
        assert_eq!(value["microphone_trace"][0]["aac_packets"][0][0], 20_000);
    }

    #[test]
    fn clip_and_diagnostics_share_a_unique_session_id() {
        let id = SessionId::new();
        assert_ne!(id, SessionId::new());
        assert_eq!(
            id.clip_filename(123),
            format!("clip-{}-123.mp4", id.as_str())
        );
        assert_eq!(
            id.diagnostic_filename(),
            format!("session-{}.jsonl", id.as_str())
        );
    }

    #[test]
    fn close_drains_and_flushes_accepted_snapshots() {
        let id = SessionId::new();
        let dir = std::env::temp_dir().join(format!("clippings-diagnostic-test-{}", id.as_str()));
        let path = dir.join(id.diagnostic_filename());
        let mut writer = DiagnosticWriter::start_at(&dir, id.clone(), identities()).unwrap();
        for i in 0..4 {
            writer.submit(i * 1_000_000, streams());
        }
        writer.close().unwrap();
        writer.close().unwrap();
        let contents = fs::read_to_string(&path).unwrap();
        let lines: Vec<Value> = contents
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[3]["recording_pts_us"], 3_000_000);
        assert_eq!(lines[3]["session_id"], id.as_str());
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
