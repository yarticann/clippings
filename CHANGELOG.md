# clippings changelog

## v0.58 (published)

- added the option to capture multiple playback devices at once with separate levels
- added a fallback mic that automatically switches back to your primary mic when it reconnects (most useful for those clipping VR)
- added manage outputs and manage microphones with individual volume sliders, live meters and mic tests
- updated the ui with rounded panels, matching buttons and side by side replay controls
- added optional ui animations in appearance settings for smoother screen changes, dialogs and button hovering

## v0.57.2 (published)

### hotfix

- errors use plain language and tell you what to try next, including when the replay buffer stops or setup fails
- errors shown in dialogs and settings also send a windows notification, even when clippings is in focus

### original release

- fixed the trim playhead going past the handles. playback stops at the end of your trim now
- video times look like 2:35 or 1:02:35 now, and you can type them like that in trim
- added max precision in settings > miscellaneous. you can turn on decimal seconds in trim, exact bytes for storage, or both
- moved idgaf mode and its background image settings to miscellaneous
- moved about to the top right
- made the app name lowercase everywhere you see it

checked tray startup with the buffer on, replay saves with and without the mic, sound imports, clip actions, trim playback and resizing, search, settings, and about. checked the setup files and ran the portable build.

## v0.57.1 (published)

### Fixed

- Fixed a crash when clippings starts in the tray and resumes the replay buffer.

## v0.57 (published)

### Added

- Added a Save clip button to Home alongside the replay buffer controls.

- Drag clips from the library into File Explorer or apps that accept MP4 file drops.

- Added theme import, export, and a dropdown with built-in and saved community color themes.
- Added still and animated background images in IDGAF mode, with a warning and an updated feature description next to the mode toggle. Background image controls are hidden when the mode is off.
- Rounded clippings buttons across the main window, settings, and app dialogs.

- Added an option to hear your microphone during a mic test.
- Added appearance settings and accent colors.

### Changed

- Shortened Settings dropdowns and numeric inputs while allowing dropdown menus to expand for longer names.

- Put the round trim handles and playback line on one timeline, and styled the clip sound volume slider to match the theme.

- Cleaned up the storage footer with a rounded panel, aligned labels, and an outlined usage bar.

- Removed Game Capture, automatic game detection, and manual window selection. clippings uses desktop capture for its lightweight replay buffer.
- Moved Home and Settings into one window with an Appearance-first Settings sidebar.
- Updated capture, trimming, and settings errors to explain known causes and give a next step. Unexpected errors identify the failed operation and point to diagnostics.

### Fixed

- Redrew wallpaper and its child controls together when resizing the window.

- Batched Home and Settings redraws and prevented the scroll viewport from copying pixels from the previous position.

- Restored clip cards immediately when reopening a minimized window.

- Fixed mixed Home and Settings frames when switching tabs with a background image.
- Registered the clippings sender for Windows notifications and released the save hotkey when the replay buffer is off.

- Made disabled buttons visually distinct and kept Remove image, Apply, and other actions unavailable until their prerequisites are met.

- Kept the clip storage footer readable when switching between light and dark themes.
- Fixed clip cards breaking up while scrolling and applied the active theme to scrollbars and the storage chart.

- Restore the last replay buffer state when clippings opens, including at Windows sign-in.
- Fixed Ctrl+A followed by Backspace inserting a stray character in search.
- Fixed capture paths for installed copies.
- Replaced the missing Windows audio device error with a message identifying the playback device or microphone and directing the user to Settings.

### Verification

- Verified desktop recording and hotkey clip saving on Windows. Verified that Start and Stop save the buffer preference and that tray launch restores both states.

- Built the Windows test executable and verified the missing playback and microphone device messages.
- Confirmed the Geometry Dash test saved a 2:50 MP4 with 1080p video at 59.99 FPS and a stereo track with audio signal. Game and mic audio were not independently verified.

### Under investigation

- Confirmed in Geometry Dash: The live cursor disappears when Game Capture attaches. Reproduced with Capture mouse cursor both on and off. Display capture also reproduces it. The active display capture was using the same Windows Graphics Capture backend with cursor recording disabled. Geometry Dash was borderless. Desktop Duplication failed before capturing frames on output 0. On the second display it captured frames while the live cursor stayed visible in Geometry Dash. The Windows Graphics Capture test on the second display also left the cursor visible. Geometry Dash was in windowed mode during that test. On the main display in borderless mode, standalone FFmpeg Windows Graphics Capture reproduced the disappearing cursor with the clippings buffer off, despite returning zero frames. With the same display and capture backend in windowed mode, frames were captured and the live cursor stayed visible. Windowed mode on the main display also kept the cursor visible with the clippings replay buffer running, confirming the workaround in the app.

## v0.56 (published)

- Fixed preview and dialog resizing, including the Trim preview and storage footer.
- Updated Setup to check for all three FFmpeg tools and install or repair the full package if needed. The portable ZIP bundles FFmpeg for offline use.
- Updated first-run setup, install and clip folder defaults, and duplicate installer protection. Upgrades preserve existing settings.
- Replaced the public Setup EXE and portable ZIP and verified both downloads against the rebuilt files.
