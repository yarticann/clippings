use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;

fn same_contents(source: &PathBuf, destination: &PathBuf) -> io::Result<bool> {
    if !destination.exists() || fs::metadata(source)?.len() != fs::metadata(destination)?.len() {
        return Ok(false);
    }
    let mut a = fs::File::open(source)?;
    let mut b = fs::File::open(destination)?;
    let mut left = [0u8; 65536];
    let mut right = [0u8; 65536];
    loop {
        let n = a.read(&mut left)?;
        if n == 0 {
            return Ok(true);
        }
        b.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
    }
}

fn stage(source: PathBuf, profile: &std::path::Path, name: &str) {
    println!("cargo:rerun-if-changed={}", source.display());
    let destination = profile.join(name);
    if !same_contents(&source, &destination).unwrap_or(false) {
        fs::copy(&source, &destination).unwrap_or_else(|error| {
            panic!(
                "stage {} to {}: {error}",
                source.display(),
                destination.display()
            )
        });
    }
    println!("cargo:rerun-if-changed={}", destination.display());
}

fn main() {
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    println!("cargo:rerun-if-env-changed=CLIPPINGS_MF_FFMPEG");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    println!("cargo:rerun-if-changed=assets/clippings.rc");
    println!("cargo:rerun-if-changed=assets/clippings.ico");
    embed_resource::compile("assets/clippings.rc", embed_resource::NONE)
        .manifest_required()
        .expect("embed clippings Windows icon");

    let sdk = PathBuf::from(
        env::var_os("FFMPEG_DIR").expect("FFMPEG_DIR must point to the shared FFmpeg SDK"),
    );
    // Cargo uses both <profile>/build/<package-hash>/out and
    // <profile>/build/<package>/<hash>/out layouts.
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let profile = out
        .ancestors()
        .find(|path| path.file_name().is_some_and(|name| name == "build"))
        .and_then(|path| path.parent())
        .expect("Cargo profile directory");
    // avcodec, avformat and avutil are linked directly. avcodec imports
    // swresample. Update this list when upgrading the shared SDK.
    for name in [
        "avcodec-63.dll",
        "avdevice-63.dll",
        "avfilter-12.dll",
        "avformat-63.dll",
        "avutil-61.dll",
        "swresample-7.dll",
        "swscale-10.dll",
    ] {
        let source = sdk.join("bin").join(name);
        stage(source, profile, name);
    }
    let mf = PathBuf::from(
        env::var_os("CLIPPINGS_MF_FFMPEG")
            .expect("CLIPPINGS_MF_FFMPEG must point to the Media Foundation helper"),
    );
    stage(mf, profile, "ffmpeg-mf.exe");
    stage(sdk.join("bin").join("ffprobe.exe"), profile, "ffprobe.exe");
    stage(sdk.join("bin").join("ffmpeg.exe"), profile, "ffmpeg.exe");
    stage(sdk.join("bin").join("ffplay.exe"), profile, "ffplay.exe");
    stage(sdk.join("bin").join("SDL2.dll"), profile, "SDL2.dll");
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64") {
        stage(
            sdk.join("bin").join("vcruntime140.dll"),
            profile,
            "vcruntime140.dll",
        );
    }
}
