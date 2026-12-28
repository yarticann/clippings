# clippings changelog

## v1.0.1

### added and changed

- changed the app background to amoled black, with clean charcoal surfaces that feel closer to discord
- made every accent-colored button and selected state follow the accent color you picked, in both light and dark mode
- kept interface icons neutral for readability: black in light mode and white in dark mode
- made the save replay sound and windows notification happen as soon as the save hotkey is accepted, instead of making you wait for the clip to finish exporting
- made recording settings apply automatically, without needing an apply button
- queued recording setting changes while a clip is saving, then applied them after the export finishes and the replay buffer resets
- moved capture display options into capture & replay
- made the saved clips and pinned dashboard cards clickable
- adjusted the dashboard cards so saved clips and pinned clips don't take up more space than they need
- made the buffer status card wider so the dashboard has more room to breathe
- made the library layout adapt better to narrower windows
- added notification controls for the main notification categories
- made clippings restore its window when you click one of its windows notifications

### fixed

- fixed button hover states reverting to the default purple instead of keeping the selected accent
- fixed selected navigation and button colors not following the selected accent in light mode
- fixed button icons picking up the accent color instead of staying black or white for the current theme
- fixed the stop buffer button using the wrong text contrast
- fixed save confirmation feedback happening only after the mp4 export completed
- kept export failure notifications separate from the immediate save confirmation, without playing the success sound twice
- improved replay buffer handling when recording settings change
- kept settings changes from interrupting a clip that's already being saved

## v1.0.0 (published)

- released the rust rewrite of clippings with a new dxgi desktop duplication and nvenc capture pipeline
- added the library for browsing, searching, playing, trimming, pinning, renaming, duplicating, deleting and opening saved clips
- added replay capture settings for clip length, fps, bitrate, resolution and encoder quality
- added playback and microphone audio capture with device selection and individual controls
- added microphone monitoring and fallback behavior
- added tray controls, save hotkeys, startup options and portable mode
- added clip sounds, notification support and storage controls
- kept the app free and open source

## v0.58 (published)

- added the option to capture multiple playback devices at once with separate levels
- added a fallback mic that automatically switches back to your primary mic when it reconnects, which is especially useful for vr
- added manage outputs and manage microphones with individual volume sliders, live meters and mic tests
- updated the ui with rounded panels, matching buttons and side-by-side replay controls
- added optional ui animations in appearance settings for smoother screen changes, dialogs and button hovering

## v0.57.2 (published)

### hotfix

- errors use plain language and tell you what to try next, including when the replay buffer stops or setup fails
- errors shown in dialogs and settings also send a windows notification, even when clippings is in focus

### original release

- fixed the trim playhead going past the handles, so playback stops at the end of your trim
- video times now look like 2:35 or 1:02:35, and you can type them like that in trim
- added max precision in settings > miscellaneous, so you can turn on decimal seconds in trim, exact bytes for storage, or both
- moved idgaf mode and its background image settings to miscellaneous
- moved about to the top right
- made the app name lowercase everywhere

- checked tray startup with the buffer on, replay saves with and without the mic, sound imports, clip actions, trim playback and resizing, search, settings and about
- checked the setup files and ran the portable build

## v0.57.1 (published)

- fixed a crash when clippings starts in the tray and resumes the replay buffer

## v0.57 (published)

### added

- added a save clip button to home alongside the replay buffer controls
- added drag-and-drop from the library into file explorer and apps that accept mp4 files
- added theme import, export and a dropdown with built-in and saved community color themes
- added still and animated background images in idgaf mode, with a warning and an updated feature description next to the mode toggle
- rounded clippings buttons across the main window, settings and app dialogs
- added an option to hear your microphone during a mic test
- added appearance settings and accent colors

### changed

- shortened settings dropdowns and numeric inputs while allowing dropdown menus to expand for longer names
- put the round trim handles and playback line on one timeline, and styled the clip sound volume slider to match the theme
- cleaned up the storage footer with a rounded panel, aligned labels and an outlined usage bar
- removed game capture, automatic game detection and manual window selection; clippings uses desktop capture for its lightweight replay buffer
- moved home and settings into one window with an appearance-first settings sidebar
- updated capture, trimming and settings errors to explain known causes and give a next step
- made unexpected errors identify the failed operation and point to diagnostics

### fixed

- redrew wallpaper and its child controls together when resizing the window
- batched home and settings redraws and prevented the scroll viewport from copying pixels from the previous position
- restored clip cards immediately when reopening a minimized window
- fixed mixed home and settings frames when switching tabs with a background image
- registered the clippings sender for windows notifications and released the save hotkey when the replay buffer is off
- made disabled buttons visually distinct and kept remove image, apply and other actions unavailable until their prerequisites are met
- kept the clip storage footer readable when switching between light and dark themes
- fixed clip cards breaking up while scrolling and applied the active theme to scrollbars and the storage chart
- restored the last replay buffer state when clippings opens, including at windows sign-in
- fixed ctrl+a followed by backspace inserting a stray character in search
- fixed capture paths for installed copies
- replaced the missing windows audio device error with a message identifying the playback device or microphone and directing the user to settings

### verification

- verified desktop recording and hotkey clip saving on windows
- verified that start and stop save the buffer preference and that tray launch restores both states
- built the windows test executable and verified the missing playback and microphone device messages
- confirmed the geometry dash test saved a 2:50 mp4 with 1080p video at 59.99 fps and a stereo track with audio signal; game and mic audio were not independently verified

### under investigation at the time

- investigated a disappearing live cursor in geometry dash when capture attaches
- reproduced the issue with both game capture and display capture, and confirmed that windowed mode kept the cursor visible as a workaround
- tested windows graphics capture and desktop duplication across both displays and different window modes

## v0.56 (published)

- fixed preview and dialog resizing, including the trim preview and storage footer
- updated setup to check for all three ffmpeg tools and install or repair the full package if needed
- made the portable zip bundle ffmpeg for offline use
- updated first-run setup, install and clip folder defaults, and duplicate installer protection
- upgrades preserve existing settings
- replaced the public setup exe and portable zip and verified both downloads against the rebuilt files
