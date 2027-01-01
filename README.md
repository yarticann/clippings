<h1><img src="rust/assets/clippings-mark.png" width="64" height="64" alt="clippings logo"> clippings</h1>

**notice: this project is vibecoded.**

A lightweight Windows replay recorder for saving the moments you just played.
The Rust 1.0 application lives in [rust/](rust/).

## Build and run

See the [Windows build guide](rust/README.md) for the Rust toolchain, FFmpeg
SDK, Media Foundation helper and build commands. NVENC capture requires a
supported NVIDIA GPU and driver.

## Features

- Save recent desktop footage with a configurable hotkey.
- Select playback and microphone devices and adjust their levels.
- Browse, pin, rename, trim and export clips.
- Configure capture, storage, appearance, startup and tray behavior.

## clippings-legacy

The pre-1.0 C# application remains at the repository root for historical
reference. Its [original README](docs/clippings-legacy/README.md),
[changelog](docs/clippings-legacy/CHANGELOG.md) and
[theme guide](docs/clippings-legacy/THEME-GUIDE.md) are preserved under
docs/clippings-legacy/. Existing [legacy releases](https://github.com/yarticann/clippings/releases)
and tags remain available. The 1.0 application is the Rust implementation in
rust/.

## License

clippings-owned code and artwork are available under the [MIT license](LICENSE).
Third-party components retain their own licenses. See the
[third-party notices](rust/packaging/THIRD-PARTY-NOTICES.md) and
[license texts](rust/packaging/notices/).
FFmpeg source and build instructions accompany the release packages as
`clippings-1.0-docs/FFmpeg-corresponding-source.zip`. See the
[replacement instructions](rust/packaging/FFMPEG-REPLACEMENT.txt) for the
shared libraries and the Media Foundation helper.
