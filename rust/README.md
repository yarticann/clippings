# clippings 1.0 for Windows

## Prerequisites

- Windows x64, Rust with the MSVC toolchain and Visual Studio C++ Build Tools
  and Windows SDK.
- A shared LGPL-compatible FFmpeg 9.0.2 SDK with D3D11VA, NVENC and the
  components recorded in packaging/ffmpeg-runtime-manifest.json. Include
  headers, import libraries, runtime DLLs and FFmpeg tools in the SDK.
- The separately built FFmpeg Media Foundation helper (ffmpeg-mf.exe).
- LLVM/libclang for ffmpeg-sys-next's bindings as required by bindgen.
- A supported NVIDIA GPU and driver for live NVENC capture.

Obtain or build the matching SDK and helper using the corresponding-source
build instructions supplied with the reviewed FFmpeg distribution. Do not
substitute an unreviewed GPL build. The SDK and helper are external build
inputs and are not checked into this repository.

## Build

Set the following environment variables to your own absolute paths in
PowerShell before building.

    $env:FFMPEG_DIR = 'C:\path\to\ffmpeg-sdk'
    $env:CLIPPINGS_MF_FFMPEG = 'C:\path\to\ffmpeg-mf.exe'
    cd rust
    cargo build --locked --release --bin clippings
    cargo test --locked
    cargo fmt --all -- --check

The SDK must contain the runtime files under bin/, including the matching
vcruntime140.dll for x64 staging. The build script stages the runtime beside
the executable. The SDK and helper must match the reviewed manifest before
packaging. Build-Release.ps1 also requires Inno Setup (ISCC.exe on PATH or
an explicit -Iscc path) and a matching corresponding-source archive.

## Tests and assets

Media fixtures in tests/fixtures are synthetic test patterns and a generated
440 Hz tone. They are not user recordings. The application assets and
clippings-owned source are MIT licensed. Third-party licenses and notices
are in packaging/notices/ and packaging/THIRD-PARTY-NOTICES.md.
