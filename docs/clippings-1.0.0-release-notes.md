# clippings 1.0.0

clippings is a Windows replay recorder that saves recent gameplay and desktop
footage. Select audio devices, configure capture and hotkeys, and browse,
trim, pin or export clips from the Library.

## Install

Download and run `clippings-1.0.0-setup.exe`. Open clippings from the Start
menu after installation.

## Portable

Extract the entire `clippings-1.0.0-portable.zip` into a writable folder and
open `clippings.exe`. Keep `portable.mode` beside the executable. Settings and
default clips are stored in the adjacent `data` folder. Disable Start with
Windows before moving or removing the portable folder.

## Requirements

Windows x64 and a supported NVIDIA GPU with a compatible driver are required
for NVENC capture.

## Source and licenses

- [clippings source](https://github.com/yarticann/clippings/tree/main/rust)
- [MIT license](https://github.com/yarticann/clippings/blob/main/LICENSE)
- [Third-party notices](https://github.com/yarticann/clippings/blob/main/rust/packaging/THIRD-PARTY-NOTICES.md)
- [FFmpeg replacement instructions](https://github.com/yarticann/clippings/blob/main/rust/packaging/FFMPEG-REPLACEMENT.txt)

The installer and portable package include `clippings-1.0-docs`, containing
FFmpeg's corresponding source archive, build instructions and license texts.
