use std::ffi::{CStr, CString};
use std::fmt;
use std::path::Path;
use std::ptr::{self, NonNull};
use std::sync::Arc;

use ffmpeg_sys_next as ff;

use super::buffer::EncodedPacket;

/// Reference-counted FFmpeg packet. Cloning uses av_packet_clone, which shares
/// the packet's refcounted data instead of copying encoded bytes.
pub struct FfmpegPacket {
    packet: NonNull<ff::AVPacket>,
}

/// Owned encoder stream metadata, including codec extradata required by MP4.
pub struct CodecParameters {
    parameters: NonNull<ff::AVCodecParameters>,
}

unsafe impl Send for CodecParameters {}
unsafe impl Sync for CodecParameters {}

impl CodecParameters {
    pub unsafe fn from_context(context: *const ff::AVCodecContext) -> Result<Self, String> {
        let raw = unsafe { ff::avcodec_parameters_alloc() };
        let Some(parameters) = NonNull::new(raw) else {
            return Err("avcodec_parameters_alloc returned null".into());
        };
        let result = unsafe { ff::avcodec_parameters_from_context(parameters.as_ptr(), context) };
        if result < 0 {
            let mut raw = parameters.as_ptr();
            unsafe { ff::avcodec_parameters_free(&mut raw) };
            return Err(ffmpeg_error(result, "avcodec_parameters_from_context"));
        }
        Ok(Self { parameters })
    }

    pub fn as_ptr(&self) -> *const ff::AVCodecParameters {
        self.parameters.as_ptr()
    }
}

impl Clone for CodecParameters {
    fn clone(&self) -> Self {
        let raw = unsafe { ff::avcodec_parameters_alloc() };
        let parameters = NonNull::new(raw).expect("avcodec_parameters_alloc failed while cloning");
        let result = unsafe { ff::avcodec_parameters_copy(parameters.as_ptr(), self.as_ptr()) };
        if result < 0 {
            let mut raw = parameters.as_ptr();
            unsafe { ff::avcodec_parameters_free(&mut raw) };
            panic!("avcodec_parameters_copy failed while cloning: {result}");
        }
        Self { parameters }
    }
}

impl Drop for CodecParameters {
    fn drop(&mut self) {
        let mut raw = self.parameters.as_ptr();
        unsafe { ff::avcodec_parameters_free(&mut raw) };
    }
}

unsafe impl Send for FfmpegPacket {}
unsafe impl Sync for FfmpegPacket {}

impl FfmpegPacket {
    /// Copies packet metadata and takes a reference to the encoded payload.
    pub unsafe fn clone_from(packet: *const ff::AVPacket) -> Result<Self, String> {
        let cloned = unsafe { ff::av_packet_clone(packet) };
        NonNull::new(cloned)
            .map(|packet| Self { packet })
            .ok_or_else(|| "av_packet_clone returned null".to_string())
    }

    pub fn as_ptr(&self) -> *const ff::AVPacket {
        self.packet.as_ptr()
    }

    pub fn into_buffer_packet(
        self,
        time_base: ff::AVRational,
    ) -> Result<EncodedPacket<Self>, String> {
        let raw = unsafe { self.packet.as_ref() };
        if raw.pts == ff::AV_NOPTS_VALUE {
            return Err("Encoded video packet has no PTS".into());
        }
        let microseconds = ff::AVRational {
            num: 1,
            den: 1_000_000,
        };
        let pts_us = unsafe { ff::av_rescale_q(raw.pts, time_base, microseconds) };
        let duration_us = unsafe { ff::av_rescale_q(raw.duration, time_base, microseconds) };
        Ok(EncodedPacket {
            pts_us,
            duration_us: duration_us.max(0),
            is_keyframe: raw.flags & ff::AV_PKT_FLAG_KEY as i32 != 0,
            size_bytes: raw.size.max(0) as usize,
            payload: self,
        })
    }
}

impl Clone for FfmpegPacket {
    fn clone(&self) -> Self {
        let packet = unsafe { ff::av_packet_clone(self.packet.as_ptr()) };
        Self {
            packet: NonNull::new(packet)
                .expect("av_packet_clone failed while cloning owned packet"),
        }
    }
}

impl Drop for FfmpegPacket {
    fn drop(&mut self) {
        unsafe {
            let mut packet = self.packet.as_ptr();
            ff::av_packet_free(&mut packet);
        }
    }
}

impl fmt::Debug for FfmpegPacket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let packet = unsafe { self.packet.as_ref() };
        f.debug_struct("FfmpegPacket")
            .field("pts", &packet.pts)
            .field("dts", &packet.dts)
            .field("size", &packet.size)
            .field(
                "keyframe",
                &(packet.flags & ff::AV_PKT_FLAG_KEY as i32 != 0),
            )
            .finish()
    }
}

fn ffmpeg_error(code: i32, operation: &str) -> String {
    let mut buffer = [0i8; 256];
    unsafe { ff::av_strerror(code, buffer.as_mut_ptr(), buffer.len()) };
    let detail = unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_string_lossy();
    format!("{operation} failed ({code}): {detail}")
}

/// Remuxes an immutable replay snapshot to MP4 without re-encoding.
///
/// codecpar must describe the encoder that produced the packets. The caller
/// keeps it valid for this call. All packets must share source_time_base.
pub unsafe fn write_mp4(
    path: &Path,
    codecpar: *const ff::AVCodecParameters,
    source_time_base: ff::AVRational,
    packets: &[Arc<EncodedPacket<FfmpegPacket>>],
) -> Result<(), String> {
    if packets.is_empty() {
        return Err("Cannot export an empty replay snapshot".into());
    }
    if codecpar.is_null() {
        return Err("Missing encoder codec parameters".into());
    }

    let path_string = path.to_string_lossy();
    let filename = CString::new(path_string.as_bytes())
        .map_err(|_| "Output path contains an interior NUL".to_string())?;
    let mut format_context: *mut ff::AVFormatContext = ptr::null_mut();

    let result = unsafe {
        ff::avformat_alloc_output_context2(
            &mut format_context,
            ptr::null(),
            ptr::null(),
            filename.as_ptr(),
        )
    };
    if result < 0 || format_context.is_null() {
        return Err(ffmpeg_error(result, "avformat_alloc_output_context2"));
    }

    let stream = unsafe { ff::avformat_new_stream(format_context, ptr::null()) };
    if stream.is_null() {
        unsafe { ff::avformat_free_context(format_context) };
        return Err("avformat_new_stream returned null".into());
    }

    let stream_copy = unsafe { ff::avcodec_parameters_copy((*stream).codecpar, codecpar) };
    if stream_copy < 0 {
        unsafe { ff::avformat_free_context(format_context) };
        return Err(ffmpeg_error(stream_copy, "avcodec_parameters_copy"));
    }
    unsafe {
        (*stream).time_base = source_time_base;
    }

    let io_result = unsafe {
        ff::avio_open(
            &mut (*format_context).pb,
            filename.as_ptr(),
            ff::AVIO_FLAG_WRITE,
        )
    };
    if io_result < 0 {
        unsafe { ff::avformat_free_context(format_context) };
        return Err(ffmpeg_error(io_result, "avio_open"));
    }

    let header_result = unsafe { ff::avformat_write_header(format_context, ptr::null_mut()) };
    if header_result < 0 {
        unsafe {
            ff::avio_closep(&mut (*format_context).pb);
            ff::avformat_free_context(format_context);
        }
        return Err(ffmpeg_error(header_result, "avformat_write_header"));
    }

    let stream_time_base = unsafe { (*stream).time_base };
    let stream_index = unsafe { (*stream).index };
    let mut write_error = None;

    for item in packets {
        let clone = unsafe { ff::av_packet_clone(item.payload.as_ptr()) };
        let Some(mut packet) = NonNull::new(clone) else {
            write_error = Some("av_packet_clone returned null during export".to_string());
            break;
        };
        unsafe {
            ff::av_packet_rescale_ts(packet.as_mut(), source_time_base, stream_time_base);
            packet.as_mut().stream_index = stream_index;
            packet.as_mut().pos = -1;
        }
        let code = unsafe {
            ff::av_interleaved_write_frame(format_context, packet.as_ptr() as *mut ff::AVPacket)
        };
        unsafe {
            let mut raw = packet.as_ptr();
            ff::av_packet_free(&mut raw);
        }
        if code < 0 {
            write_error = Some(ffmpeg_error(code, "av_interleaved_write_frame"));
            break;
        }
    }

    if write_error.is_none() {
        let trailer = unsafe { ff::av_write_trailer(format_context) };
        if trailer < 0 {
            write_error = Some(ffmpeg_error(trailer, "av_write_trailer"));
        }
    }
    unsafe {
        ff::avio_closep(&mut (*format_context).pb);
        ff::avformat_free_context(format_context);
    }

    if let Some(error) = write_error {
        return Err(error);
    }
    Ok(())
}

/// Description of one encoded stream in a multi-stream replay export.
/// codecpar must remain valid for the duration of write_mp4_multistream.
pub struct StreamSpec {
    pub stream_id: u32,
    pub codecpar: *const ff::AVCodecParameters,
    pub source_time_base: ff::AVRational,
}

/// Remuxes synchronized encoded packets from multiple streams into one MP4.
/// Packet timestamps are rescaled from each stream's own source time base;
/// the muxer interleaves streams using DTS. Encoded payloads are not re-encoded.
pub unsafe fn write_mp4_multistream(
    path: &Path,
    streams: &[StreamSpec],
    packets: &[Arc<super::multistream::TimedPacket<FfmpegPacket>>],
) -> Result<(), String> {
    if streams.is_empty() {
        return Err("Cannot export without stream descriptions".into());
    }
    if packets.is_empty() {
        return Err("Cannot export an empty replay snapshot".into());
    }
    for spec in streams {
        if spec.codecpar.is_null() {
            return Err(format!(
                "Missing codec parameters for stream {}",
                spec.stream_id
            ));
        }
    }

    let path_string = path.to_string_lossy();
    let filename = CString::new(path_string.as_bytes())
        .map_err(|_| "Output path contains an interior NUL".to_string())?;
    let mut format_context: *mut ff::AVFormatContext = ptr::null_mut();
    let alloc = unsafe {
        ff::avformat_alloc_output_context2(
            &mut format_context,
            ptr::null(),
            ptr::null(),
            filename.as_ptr(),
        )
    };
    if alloc < 0 || format_context.is_null() {
        return Err(ffmpeg_error(alloc, "avformat_alloc_output_context2"));
    }

    let mut output_streams: Vec<(*mut ff::AVStream, u32, ff::AVRational)> =
        Vec::with_capacity(streams.len());
    for spec in streams {
        let output = unsafe { ff::avformat_new_stream(format_context, ptr::null()) };
        if output.is_null() {
            unsafe { ff::avformat_free_context(format_context) };
            return Err(format!(
                "avformat_new_stream failed for stream {}",
                spec.stream_id
            ));
        }
        let copied = unsafe { ff::avcodec_parameters_copy((*output).codecpar, spec.codecpar) };
        if copied < 0 {
            unsafe { ff::avformat_free_context(format_context) };
            return Err(ffmpeg_error(copied, "avcodec_parameters_copy"));
        }
        unsafe {
            (*output).time_base = spec.source_time_base;
        }
        output_streams.push((output, spec.stream_id, spec.source_time_base));
    }

    let io = unsafe {
        ff::avio_open(
            &mut (*format_context).pb,
            filename.as_ptr(),
            ff::AVIO_FLAG_WRITE,
        )
    };
    if io < 0 {
        unsafe { ff::avformat_free_context(format_context) };
        return Err(ffmpeg_error(io, "avio_open"));
    }
    let header = unsafe { ff::avformat_write_header(format_context, ptr::null_mut()) };
    if header < 0 {
        unsafe {
            ff::avio_closep(&mut (*format_context).pb);
            ff::avformat_free_context(format_context);
        }
        return Err(ffmpeg_error(header, "avformat_write_header"));
    }

    // Exported clips must have a local timeline starting at zero. The replay
    // buffer uses capture-relative monotonic timestamps, which can be many
    // seconds into the current capture session by the time the user saves.
    // Use one shared origin for every stream so A/V synchronization is retained.
    let clip_origin_us = packets.iter().map(|item| item.pts_us).min().unwrap_or(0);

    let mut write_error = None;
    for item in packets {
        let Some((output, _, source_tb)) = output_streams
            .iter()
            .find(|(_, id, _)| *id == item.stream_id)
        else {
            write_error = Some(format!(
                "Packet references unknown stream {}",
                item.stream_id
            ));
            break;
        };
        let cloned = unsafe { ff::av_packet_clone(item.payload.as_ptr()) };
        let Some(mut packet) = NonNull::new(cloned) else {
            write_error = Some("av_packet_clone returned null during multi-stream export".into());
            break;
        };
        let output_tb = unsafe { (**output).time_base };
        let stream_index = unsafe { (**output).index };
        let microseconds = ff::AVRational {
            num: 1,
            den: 1_000_000,
        };
        unsafe {
            ff::av_packet_rescale_ts(packet.as_mut(), *source_tb, output_tb);
            // Rebase each packet onto the clip-local timeline while preserving
            // its encoder DTS-to-PTS offset (including B-frame delay).
            let clip_relative_pts_us = item.pts_us.saturating_sub(clip_origin_us);
            let normalized_pts = ff::av_rescale_q(clip_relative_pts_us, microseconds, output_tb);
            let shift = normalized_pts.saturating_sub(packet.as_ref().pts);
            packet.as_mut().pts = normalized_pts;
            if packet.as_ref().dts != ff::AV_NOPTS_VALUE {
                packet.as_mut().dts = packet.as_ref().dts.saturating_add(shift);
            }
            packet.as_mut().duration = ff::av_rescale_q(item.duration_us, microseconds, output_tb);
            packet.as_mut().stream_index = stream_index;
            packet.as_mut().pos = -1;
        }
        let code = unsafe {
            ff::av_interleaved_write_frame(format_context, packet.as_ptr() as *mut ff::AVPacket)
        };
        unsafe {
            let mut raw = packet.as_ptr();
            ff::av_packet_free(&mut raw);
        }
        if code < 0 {
            write_error = Some(ffmpeg_error(code, "av_interleaved_write_frame"));
            break;
        }
    }

    if write_error.is_none() {
        let trailer = unsafe { ff::av_write_trailer(format_context) };
        if trailer < 0 {
            write_error = Some(ffmpeg_error(trailer, "av_write_trailer"));
        }
    }
    unsafe {
        ff::avio_closep(&mut (*format_context).pb);
        ff::avformat_free_context(format_context);
    }
    if let Some(error) = write_error {
        return Err(error);
    }
    Ok(())
}
