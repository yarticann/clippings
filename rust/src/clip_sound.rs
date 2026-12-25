//! Clip-save sound preparation and lightweight Windows playback.
use std::ffi::c_void;
use std::fs;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::SystemTime;

#[link(name = "winmm")]
unsafe extern "system" {
    fn PlaySoundW(sound: *const c_void, module: *mut c_void, flags: u32) -> i32;
}

static NEXT_FILE: AtomicU64 = AtomicU64::new(0);
static PLAYING: AtomicUsize = AtomicUsize::new(0);
const MAX_SOURCE_BYTES: u64 = 100 * 1024 * 1024;
const MAX_WAVE_BYTES: u64 = 2 * 1024 * 1024;

pub fn stop_clip_sound() {
    if PLAYING.swap(0, Ordering::AcqRel) != 0 {
        unsafe {
            PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0);
        }
    }
}

fn source_metadata(path: &Path) -> Result<(u64, Option<SystemTime>), String> {
    let extension = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    if !["wav", "mp3", "ogg"]
        .iter()
        .any(|ext| extension.eq_ignore_ascii_case(ext))
    {
        return Err("Choose a WAV, MP3 or OGG file.".into());
    }
    let metadata = fs::metadata(path).map_err(|e| format!("Clip sound is unavailable: {e}"))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_SOURCE_BYTES {
        return Err("Clip sound must be a nonempty file no larger than 100 MiB.".into());
    }
    Ok((metadata.len(), metadata.modified().ok()))
}

pub struct PreparedSound {
    source: PathBuf,
    metadata: (u64, Option<SystemTime>),
    wave: Vec<u8>,
    scaled: Mutex<(u32, Vec<u8>)>,
}

/// Resolve the sound used by the existing Windows information beep.
pub fn system_asterisk_path() -> Result<PathBuf, String> {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows::core::{PCWSTR, w};
    let mut buffer = vec![0u16; 32768];
    let mut bytes = (buffer.len() * 2) as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("AppEvents\\Schemes\\Apps\\.Default\\SystemAsterisk\\.Current"),
            PCWSTR::null(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if result.0 != 0 {
        return Err("The Windows information sound is unavailable for volume adjustment.".into());
    }
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    if end == 0 {
        return Err("The Windows information sound is disabled.".into());
    }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&buffer[..end])))
}

/// Scale only PCM data in a decoded WAV, leaving the source and header intact.
fn scaled_wave(wave: &[u8], volume: u32) -> Result<Vec<u8>, String> {
    if wave.len() < 12 || &wave[..4] != b"RIFF" || &wave[8..12] != b"WAVE" {
        return Err("Invalid WAV header.".into());
    }
    let mut result = wave.to_vec();
    let mut offset = 12usize;
    let mut pcm16 = false;
    while offset + 8 <= wave.len() {
        let size = u32::from_le_bytes(wave[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let start = offset + 8;
        let end = start
            .checked_add(size)
            .filter(|&end| end <= wave.len())
            .ok_or_else(|| "Invalid WAV chunk.".to_string())?;
        match &wave[offset..offset + 4] {
            b"fmt " if size >= 16 => {
                pcm16 = u16::from_le_bytes(wave[start..start + 2].try_into().unwrap()) == 1
                    && u16::from_le_bytes(wave[start + 14..start + 16].try_into().unwrap()) == 16;
            }
            b"data" if pcm16 => {
                for sample in result[start..end].chunks_exact_mut(2) {
                    let value = i16::from_le_bytes([sample[0], sample[1]]) as i32;
                    let scaled = (value * volume.min(100) as i32 / 100) as i16;
                    sample.copy_from_slice(&scaled.to_le_bytes());
                }
                return Ok(result);
            }
            _ => {}
        }
        offset = end.saturating_add(size & 1);
    }
    Err("Decoded sound is not 16-bit PCM WAV.".into())
}

impl PreparedSound {
    /// Decode once on the existing background executor. Limit playback to ten
    /// seconds and keep the resulting PCM in memory for asynchronous WinMM use.
    pub fn prepare(source: PathBuf, data_directory: PathBuf) -> Result<Self, String> {
        let metadata = source_metadata(&source)?;
        fs::create_dir_all(&data_directory)
            .map_err(|e| format!("Cannot create sound cache: {e}"))?;
        let id = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let output = data_directory.join(format!(
            ".clip-sound-{}-{nonce}-{id}.wav",
            std::process::id()
        ));
        // Reserve our own temporary file and never overwrite an existing file.
        let _file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output)
            .map_err(|e| format!("Cannot create sound cache: {e}"))?;
        drop(_file);
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        let _cleanup = Cleanup(output.clone());
        let ffmpeg = std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name("ffmpeg.exe");
        let status = Command::new(&ffmpeg)
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .args([
                "-nostdin",
                "-v",
                "error",
                "-protocol_whitelist",
                "file,pipe",
                "-i",
            ])
            .arg(&source)
            .args([
                "-map",
                "0:a:0",
                "-vn",
                "-t",
                "10",
                "-ac",
                "2",
                "-ar",
                "44100",
                "-c:a",
                "pcm_s16le",
                "-f",
                "wav",
                "-y",
            ])
            .arg(&output)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("Cannot run bundled FFmpeg: {e}"))?;
        if !status.success() {
            return Err("FFmpeg could not decode this sound. Choose another file.".into());
        }
        let size = fs::metadata(&output).map_err(|e| e.to_string())?.len();
        if size > MAX_WAVE_BYTES {
            return Err("Decoded sound exceeds the size limit.".into());
        }
        let wave = fs::read(&output).map_err(|e| format!("Cannot read decoded sound: {e}"))?;
        if wave.len() < 44 || &wave[..4] != b"RIFF" || &wave[8..12] != b"WAVE" {
            return Err("Decoded sound is not a valid WAV file.".into());
        }
        Ok(Self {
            source,
            metadata,
            wave,
            scaled: Mutex::new((100, Vec::new())),
        })
    }

    pub fn source(&self) -> &Path {
        &self.source
    }

    pub fn validate(&self) -> Result<(), String> {
        if source_metadata(&self.source)? != self.metadata {
            return Err("Clip sound changed. Browse to the file again to reload it.".into());
        }
        Ok(())
    }

    pub fn play_at_volume(&self, volume: u32) -> Result<(), String> {
        if volume == 0 {
            stop_clip_sound();
            return Ok(());
        }
        self.validate()?;
        let mut scaled = self
            .scaled
            .lock()
            .map_err(|_| "Sound buffer unavailable.".to_string())?;
        let ptr = if volume >= 100 {
            self.wave.as_ptr()
        } else {
            if scaled.0 != volume {
                let old = scaled.1.as_ptr() as usize;
                if PLAYING
                    .compare_exchange(old, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    unsafe {
                        PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0);
                    }
                }
                scaled.1 = scaled_wave(&self.wave, volume)?;
                scaled.0 = volume;
            }
            scaled.1.as_ptr()
        } as *const c_void;
        // SND_ASYNC | SND_NODEFAULT | SND_MEMORY
        if unsafe { PlaySoundW(ptr, std::ptr::null_mut(), 0x0001 | 0x0002 | 0x0004) } == 0 {
            return Err("Windows could not play the selected clip sound.".into());
        }
        PLAYING.store(ptr as usize, Ordering::Release);
        Ok(())
    }
}

impl Drop for PreparedSound {
    fn drop(&mut self) {
        let ptr = self.wave.as_ptr() as usize;
        let scaled_ptr = self
            .scaled
            .get_mut()
            .map(|s| s.1.as_ptr() as usize)
            .unwrap_or(0);
        let playing = PLAYING.load(Ordering::Acquire);
        if (playing == ptr || playing == scaled_ptr)
            && playing != 0
            && PLAYING
                .compare_exchange(playing, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            // Stop asynchronous playback before releasing the PCM buffer.
            unsafe {
                PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_or_unsupported_files_are_reported() {
        let missing = std::env::temp_dir().join("clippings-nonexistent-test-sound.wav");
        assert!(
            source_metadata(&missing)
                .unwrap_err()
                .contains("unavailable")
        );
        assert!(
            source_metadata(Path::new("sound.txt"))
                .unwrap_err()
                .contains("WAV")
        );
    }

    #[test]
    fn removed_source_cannot_play_cached_sound() {
        let path = std::env::temp_dir().join(format!(
            "clippings-sound-validation-{}-{}.wav",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&path, b"test metadata").unwrap();
        let sound = PreparedSound {
            metadata: source_metadata(&path).unwrap(),
            source: path.clone(),
            wave: Vec::new(),
            scaled: Mutex::new((100, Vec::new())),
        };
        fs::remove_file(path).unwrap();
        assert!(sound.validate().unwrap_err().contains("unavailable"));
    }

    #[test]
    fn volume_scales_pcm_without_changing_source_or_header() {
        let mut wave = Vec::new();
        wave.extend_from_slice(b"RIFF");
        wave.extend_from_slice(&40u32.to_le_bytes());
        wave.extend_from_slice(b"WAVEfmt ");
        wave.extend_from_slice(&16u32.to_le_bytes());
        wave.extend_from_slice(&1u16.to_le_bytes());
        wave.extend_from_slice(&1u16.to_le_bytes());
        wave.extend_from_slice(&44100u32.to_le_bytes());
        wave.extend_from_slice(&88200u32.to_le_bytes());
        wave.extend_from_slice(&2u16.to_le_bytes());
        wave.extend_from_slice(&16u16.to_le_bytes());
        wave.extend_from_slice(b"data");
        wave.extend_from_slice(&4u32.to_le_bytes());
        wave.extend_from_slice(&10000i16.to_le_bytes());
        wave.extend_from_slice(&(-10000i16).to_le_bytes());
        let half = scaled_wave(&wave, 50).unwrap();
        assert_eq!(&half[..44], &wave[..44]);
        assert_eq!(i16::from_le_bytes(half[44..46].try_into().unwrap()), 5000);
        assert_eq!(i16::from_le_bytes(half[46..48].try_into().unwrap()), -5000);
        assert_eq!(&scaled_wave(&wave, 0).unwrap()[44..], &[0, 0, 0, 0]);
        assert_eq!(scaled_wave(&wave, 100).unwrap(), wave);
        assert!(scaled_wave(b"invalid", 50).is_err());
    }
}
