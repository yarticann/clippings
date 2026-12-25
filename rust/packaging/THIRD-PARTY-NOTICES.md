# Third-party notices

clippings uses FFmpeg 9.0.2 under the GNU Lesser General Public License
version 2.1 or later. The shared build and the separate Media Foundation helper
are documented in ffmpeg-runtime-manifest.json. The matching source archive
and build scripts accompany the application as FFmpeg-corresponding-source.zip.
License text and upstream notices are in the notices directory.

The shared FFmpeg build uses SDL2 2.32.10 for ffplay. SDL2 is distributed under
the zlib license. The included notices also cover the BSD option for HIDAPI
and the yuv2rgb license. The HIDAPI source offers a GPL option and alternative
BSD/original licenses. This inventory selects the BSD option.

The NVIDIA codec headers n13.0.19.1 carry the MIT license. The NVIDIA driver and
NVENC implementation are supplied by the user’s NVIDIA installation and are not
included. Windows supplies Media Foundation, D3D11 and system DLLs. The separate
software H.264 helper requests the Windows software encoder.

vcruntime140.dll is subject to Microsoft Visual Studio redistribution terms.
Confirm the distributor's license and the applicable REDIST list before
shipping. See Microsoft's redistribution documentation at
https://learn.microsoft.com/en-us/cpp/windows/redistributing-visual-cpp-files

FFmpeg's licensing checklist is available at https://ffmpeg.org/legal.html .
H.264 and AAC patent obligations require independent review for the intended
markets. This notice does not establish legal compliance.

## SeaHash 4.1.0

SeaHash is distributed under the MIT license. Attribution is to ticki and
Tom Almeida, as listed in the published 4.1.0 manifest. The notice is in
[notices/Rust/seahash-4.1.0/LICENSE-MIT](notices/Rust/seahash-4.1.0/LICENSE-MIT).

The upstream package declares MIT and lists these authors. The copyright
line uses the available attribution without an unverified year. The published
crate does not contain a separate original copyright notice.

- Upstream: https://gitlab.redox-os.org/redox-os/seahash
- Manifest: https://docs.rs/crate/seahash/4.1.0/source/Cargo.toml
- License text: https://spdx.org/licenses/MIT.html

## Rust dependencies

The Windows dependency inventory, license texts and upstream notice provenance
are in [notices/Rust](notices/Rust/README.txt). Individual dependencies retain
their respective license terms. Review the inventory against each release's
actual dependency graph and bundled assets.
