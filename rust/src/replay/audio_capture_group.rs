use std::collections::BTreeMap;

use super::audio_capture::{CaptureEndpoint, CaptureMessage, CaptureWorker};
use super::audio_diagnostics::StreamAudioDiagnostics;
use super::audio_mixer::{AudioMixer, TimedAudioBlock};

#[derive(Default)]
pub struct CaptureWorkerGroup {
    workers: BTreeMap<u32, CaptureWorker>,
}

impl CaptureWorkerGroup {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, endpoint: CaptureEndpoint) -> Result<(), String> {
        if self.workers.contains_key(&endpoint.stream_id) {
            return Err(format!(
                "audio stream ID {} is already active",
                endpoint.stream_id
            ));
        }
        let worker = CaptureWorker::spawn(endpoint.clone())?;
        self.workers.insert(endpoint.stream_id, worker);
        Ok(())
    }

    pub fn remove(&mut self, stream_id: u32) {
        if let Some(mut worker) = self.workers.remove(&stream_id) {
            worker.stop();
        }
    }

    pub fn drain_ready(&self) -> Vec<(u32, CaptureMessage)> {
        let mut messages = Vec::new();
        for (stream_id, worker) in &self.workers {
            loop {
                match worker.try_recv() {
                    Ok(message) => messages.push((*stream_id, message)),
                    Err(std::sync::mpsc::TryRecvError::Empty)
                    | Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                }
            }
        }
        messages
    }

    /// Drains all ready endpoint packets into the shared QPC-timestamped mixer.
    /// Returns endpoint-specific errors for timestamp-invalid or malformed blocks.
    pub fn drain_into_mixer(&self, mixer: &mut AudioMixer) -> Vec<(u32, String)> {
        let mut errors = Vec::new();
        for (stream_id, message) in self.drain_ready() {
            match message {
                CaptureMessage::Started { .. } => {}
                CaptureMessage::Block(block) => {
                    if let Err(error) = mixer.push(TimedAudioBlock::from(block)) {
                        errors.push((stream_id, error.to_string()));
                    }
                }
                CaptureMessage::Failed { error, .. } => errors.push((stream_id, error)),
            }
        }
        errors
    }
    pub fn dropped_blocks(&self) -> u64 {
        self.workers
            .values()
            .map(CaptureWorker::dropped_blocks)
            .sum()
    }

    pub fn diagnostics(&self) -> Vec<StreamAudioDiagnostics> {
        self.workers
            .iter()
            .map(|(&stream_id, worker)| StreamAudioDiagnostics {
                stream_id,
                capture: worker.diagnostics(),
                ..StreamAudioDiagnostics::default()
            })
            .collect()
    }

    pub fn active_streams(&self) -> usize {
        self.workers.len()
    }

    pub fn contains(&self, stream_id: u32) -> bool {
        self.workers.contains_key(&stream_id)
    }

    pub fn stop_all(&mut self) {
        for (_, mut worker) in std::mem::take(&mut self.workers) {
            worker.stop();
        }
    }
}

impl Drop for CaptureWorkerGroup {
    fn drop(&mut self) {
        self.stop_all();
    }
}
