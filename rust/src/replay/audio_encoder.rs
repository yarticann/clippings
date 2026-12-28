use std::ptr::{self, NonNull};

use ffmpeg_sys_next as ff;

use super::ffmpeg_packet::{CodecParameters, FfmpegPacket};
use super::multistream::TimedPacket;

fn error_text(code: i32, operation: &str) -> String {
    let mut buffer = [0i8; 256];
    unsafe { ff::av_strerror(code, buffer.as_mut_ptr(), buffer.len()) };
    let detail = unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) }.to_string_lossy();
    format!("{operation} failed ({code}): {detail}")
}

/// Low-latency AAC encoder for the mixed 48 kHz stereo float stream.
/// Input is interleaved f32; AAC's planar encoder input is assembled in
/// frame-sized chunks without a resampling stage.
pub struct AacEncoder {
    context: NonNull<ff::AVCodecContext>,
    packet: NonNull<ff::AVPacket>,
    pending: Vec<f32>,
    frame_size: usize,
    next_pts: i64,
    stream_id: u32,
}

impl AacEncoder {
    pub fn new(stream_id: u32, bitrate: i64) -> Result<Self, String> {
        unsafe {
            let codec = ff::avcodec_find_encoder(ff::AVCodecID::AV_CODEC_ID_AAC);
            if codec.is_null() {
                return Err("FFmpeg AAC encoder is unavailable".into());
            }
            let context = NonNull::new(ff::avcodec_alloc_context3(codec))
                .ok_or_else(|| "avcodec_alloc_context3 returned null".to_string())?;
            let ctx = context.as_ptr();
            (*ctx).sample_rate = 48_000;
            (*ctx).sample_fmt = ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP;
            (*ctx).bit_rate = bitrate.max(64_000);
            (*ctx).time_base = ff::AVRational {
                num: 1,
                den: 48_000,
            };
            ff::av_channel_layout_default(&mut (*ctx).ch_layout, 2);

            let opened = ff::avcodec_open2(ctx, codec, ptr::null_mut());
            if opened < 0 {
                ff::avcodec_free_context(&mut (context.as_ptr()));
                return Err(error_text(opened, "open AAC encoder"));
            }
            let frame_size = (*ctx).frame_size.max(1024) as usize;
            let packet = match NonNull::new(ff::av_packet_alloc()) {
                Some(packet) => packet,
                None => {
                    ff::avcodec_free_context(&mut (context.as_ptr()));
                    return Err("av_packet_alloc returned null".into());
                }
            };
            Ok(Self {
                context,
                packet,
                pending: Vec::with_capacity(frame_size * 2 * 4),
                frame_size,
                next_pts: 0,
                stream_id,
            })
        }
    }

    pub fn frame_size(&self) -> usize {
        self.frame_size
    }

    /// Accepts any number of interleaved stereo samples. Output packets are
    /// emitted whenever a complete AAC frame has accumulated.
    pub fn push_interleaved(
        &mut self,
        samples: &[f32],
    ) -> Result<Vec<TimedPacket<FfmpegPacket>>, String> {
        if samples.len() % 2 != 0 {
            return Err("Stereo input must contain an even number of samples".into());
        }
        self.pending.extend_from_slice(samples);
        let frame_samples = self.frame_size * 2;
        let mut output = Vec::new();
        while self.pending.len() >= frame_samples {
            let chunk: Vec<f32> = self.pending.drain(..frame_samples).collect();
            output.extend(self.encode_frame(&chunk)?);
        }
        Ok(output)
    }

    /// Flushes a final partial frame with silence padding, then drains AAC delay.
    pub fn finish(&mut self) -> Result<Vec<TimedPacket<FfmpegPacket>>, String> {
        let mut output = Vec::new();
        if !self.pending.is_empty() {
            let target = self.frame_size * 2;
            self.pending.resize(target, 0.0);
            let chunk = std::mem::take(&mut self.pending);
            output.extend(self.encode_frame(&chunk)?);
        }
        unsafe {
            let sent = ff::avcodec_send_frame(self.context.as_ptr(), ptr::null());
            if sent < 0 {
                return Err(error_text(sent, "flush AAC encoder"));
            }
        }
        output.extend(self.drain_packets()?);
        Ok(output)
    }

    fn encode_frame(
        &mut self,
        interleaved: &[f32],
    ) -> Result<Vec<TimedPacket<FfmpegPacket>>, String> {
        unsafe {
            let frame = NonNull::new(ff::av_frame_alloc())
                .ok_or_else(|| "av_frame_alloc returned null".to_string())?;
            let raw = frame.as_ptr();
            (*raw).format = (*self.context.as_ptr()).sample_fmt as i32;
            (*raw).sample_rate = 48_000;
            (*raw).nb_samples = self.frame_size as i32;
            (*raw).pts = self.next_pts;
            let layout = ff::av_channel_layout_copy(
                &mut (*raw).ch_layout,
                &(*self.context.as_ptr()).ch_layout,
            );
            if layout < 0 {
                let mut f = raw;
                ff::av_frame_free(&mut f);
                return Err(error_text(layout, "copy AAC channel layout"));
            }
            let allocated = ff::av_frame_get_buffer(raw, 0);
            if allocated < 0 {
                let mut f = raw;
                ff::av_frame_free(&mut f);
                return Err(error_text(allocated, "allocate AAC frame buffer"));
            }
            let left = (*raw).data[0].cast::<f32>();
            let right = (*raw).data[1].cast::<f32>();
            for index in 0..self.frame_size {
                *left.add(index) = interleaved[index * 2];
                *right.add(index) = interleaved[index * 2 + 1];
            }
            self.next_pts += self.frame_size as i64;
            let sent = ff::avcodec_send_frame(self.context.as_ptr(), raw);
            let mut f = raw;
            ff::av_frame_free(&mut f);
            if sent < 0 {
                return Err(error_text(sent, "send AAC frame"));
            }
        }
        self.drain_packets()
    }

    fn drain_packets(&mut self) -> Result<Vec<TimedPacket<FfmpegPacket>>, String> {
        let mut output = Vec::new();
        loop {
            let received =
                unsafe { ff::avcodec_receive_packet(self.context.as_ptr(), self.packet.as_ptr()) };
            if received < 0 {
                break;
            }
            let retained = unsafe { FfmpegPacket::clone_from(self.packet.as_ptr())? };
            let raw = unsafe { self.packet.as_ref() };
            if raw.pts == ff::AV_NOPTS_VALUE {
                unsafe { ff::av_packet_unref(self.packet.as_ptr()) };
                return Err("AAC encoder returned a packet without PTS".into());
            }
            let time_base = unsafe { (*self.context.as_ptr()).time_base };
            let microseconds = ff::AVRational {
                num: 1,
                den: 1_000_000,
            };
            let pts_us = unsafe { ff::av_rescale_q(raw.pts, time_base, microseconds) };
            let duration_us = unsafe { ff::av_rescale_q(raw.duration, time_base, microseconds) };
            output.push(TimedPacket {
                stream_id: self.stream_id,
                pts_us,
                duration_us: duration_us.max(0),
                is_video_keyframe: false,
                size_bytes: raw.size.max(0) as usize,
                payload: retained,
            });
            unsafe { ff::av_packet_unref(self.packet.as_ptr()) };
        }
        Ok(output)
    }

    pub fn owned_codec_parameters(&self) -> Result<CodecParameters, String> {
        unsafe { CodecParameters::from_context(self.context.as_ptr()) }
    }

    pub fn codec_parameters(&self) -> Result<*mut ff::AVCodecParameters, String> {
        unsafe {
            let parameters = NonNull::new(ff::avcodec_parameters_alloc())
                .ok_or_else(|| "avcodec_parameters_alloc returned null".to_string())?;
            let copied =
                ff::avcodec_parameters_from_context(parameters.as_ptr(), self.context.as_ptr());
            if copied < 0 {
                let mut raw = parameters.as_ptr();
                ff::avcodec_parameters_free(&mut raw);
                return Err(error_text(copied, "copy AAC codec parameters"));
            }
            Ok(parameters.as_ptr())
        }
    }

    pub fn time_base(&self) -> ff::AVRational {
        unsafe { (*self.context.as_ptr()).time_base }
    }
}

impl Drop for AacEncoder {
    fn drop(&mut self) {
        unsafe {
            let mut packet = self.packet.as_ptr();
            ff::av_packet_free(&mut packet);
            let mut context = self.context.as_ptr();
            ff::avcodec_free_context(&mut context);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aac_round_trip_preserves_distinct_stereo_levels() {
        let mut encoder = AacEncoder::new(1, 192_000).unwrap();
        let parameters = encoder.owned_codec_parameters().unwrap();
        let mut samples = Vec::new();
        for frame in 0..24_000 {
            let t = frame as f32 / 48_000.0;
            samples.push((t * 440.0 * std::f32::consts::TAU).sin() * 0.2);
            samples.push((t * 880.0 * std::f32::consts::TAU).sin() * 0.05);
        }
        let mut packets = encoder.push_interleaved(&samples).unwrap();
        packets.extend(encoder.finish().unwrap());
        unsafe {
            let codec = ff::avcodec_find_decoder(ff::AVCodecID::AV_CODEC_ID_AAC);
            assert!(!codec.is_null());
            let mut context = ff::avcodec_alloc_context3(codec);
            assert!(!context.is_null());
            assert_eq!(
                ff::avcodec_parameters_to_context(context, parameters.as_ptr()),
                0
            );
            assert_eq!(ff::avcodec_open2(context, codec, ptr::null_mut()), 0);
            let mut frame = ff::av_frame_alloc();
            assert!(!frame.is_null());
            let mut energy = [0.0f64; 2];
            let mut frames = 0usize;
            let mut drain = || {
                loop {
                    let result = ff::avcodec_receive_frame(context, frame);
                    if result < 0 {
                        assert!(
                            result == -11 || result == ff::AVERROR_EOF,
                            "decode: {result}"
                        );
                        break;
                    }
                    assert_eq!(
                        (*frame).format,
                        ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP as i32
                    );
                    assert_eq!((*frame).ch_layout.nb_channels, 2);
                    assert_eq!((*frame).sample_rate, 48_000);
                    for channel in 0..2 {
                        let data = (*(*frame).extended_data.add(channel)).cast::<f32>();
                        for i in 0..(*frame).nb_samples as usize {
                            let sample = *data.add(i);
                            assert!(sample.is_finite());
                            energy[channel] += f64::from(sample).powi(2);
                        }
                    }
                    frames += (*frame).nb_samples as usize;
                    ff::av_frame_unref(frame);
                }
            };
            for packet in &packets {
                assert_eq!(ff::avcodec_send_packet(context, packet.payload.as_ptr()), 0);
                drain();
            }
            assert_eq!(ff::avcodec_send_packet(context, ptr::null()), 0);
            drain();
            assert!(frames >= 24_000);
            let rms = energy.map(|e| (e / frames as f64).sqrt());
            assert!((0.12..0.16).contains(&rms[0]), "{rms:?}");
            assert!((0.03..0.045).contains(&rms[1]), "{rms:?}");
            ff::av_frame_free(&mut frame);
            ff::avcodec_free_context(&mut context);
        }
    }

    #[test]
    fn encodes_and_flushes_48khz_stereo_float_audio() {
        let mut encoder = AacEncoder::new(1, 192_000).expect("AAC encoder should open");
        let mut packets = Vec::new();
        // Simulate ten 20 ms mixer blocks (960 stereo frames each).
        for block in 0..10 {
            let mut samples = Vec::with_capacity(960 * 2);
            for frame in 0..960 {
                let t = (block * 960 + frame) as f32 / 48_000.0;
                let sample = (t * 440.0 * std::f32::consts::TAU).sin() * 0.1;
                samples.push(sample);
                samples.push(sample);
            }
            packets.extend(encoder.push_interleaved(&samples).expect("AAC encode"));
        }
        packets.extend(encoder.finish().expect("AAC flush"));
        assert!(!packets.is_empty());
        assert!(packets.iter().all(|packet| packet.stream_id == 1));
        assert!(packets.iter().all(|packet| packet.size_bytes > 0));
        assert!(
            packets
                .windows(2)
                .all(|pair| pair[0].pts_us <= pair[1].pts_us)
        );
    }
}
