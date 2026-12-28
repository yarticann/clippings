use crate::settings::{HotkeyAction, HotkeySettings};
use futures::channel::mpsc::UnboundedSender;
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP, WM_HOTKEY, WM_QUIT,
};

const HOTKEY_IDS: [(HotkeyAction, i32); 3] = [
    (HotkeyAction::SaveReplay, 1),
    (HotkeyAction::ToggleCapture, 2),
    (HotkeyAction::ToggleVisibility, 3),
];
const APPLY_BINDINGS_MESSAGE: u32 = WM_APP + 1;

#[derive(Clone, Debug)]
pub enum HotkeyEvent {
    Trigger(HotkeyAction),
    Registration(String),
}

enum Command {
    Apply(HotkeySettings, Sender<Result<(), String>>),
}

pub struct HotkeyManager {
    commands: Sender<Command>,
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl HotkeyManager {
    pub fn start(
        settings: HotkeySettings,
        events: UnboundedSender<crate::runtime_health::Command<HotkeyEvent>>,
    ) -> Result<Self, String> {
        if let Some((left, right)) = settings.conflict() {
            return Err(format!("{} conflicts with {}", left.label(), right.label()));
        }
        for action in HotkeyAction::ALL {
            let binding = settings.binding(action);
            if binding.is_bound() && binding.virtual_key().is_none() {
                return Err(format!("Unsupported shortcut: {}", binding.display()));
            }
        }
        let (commands, command_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("clippings-global-hotkeys".into())
            .spawn(move || {
                let mut health = crate::runtime_health::WorkerGuard::enter(crate::runtime_health::Loop::Hotkeys);
                let thread_id = unsafe { GetCurrentThreadId() };
                crate::runtime_health::hotkey_thread(thread_id);
                let mut message = MSG::default();
                unsafe {
                    let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
                }
                let mut current = settings;
                let initial_error = register_all(&current);
                let _ = ready_tx.send(thread_id);
                if let Some(error) = initial_error {
                    let command = crate::runtime_health::command("hotkeys", HotkeyEvent::Registration(error));
                    crate::runtime_health::dispatch(&events, "hotkeys", command);
                }
                loop {
                    let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
                    if result.0 <= 0 || message.message == WM_QUIT {
                        if result.0 < 0 { health.fail("Hotkey GetMessageW failed"); }
                        break;
                    }
                    if message.message == crate::runtime_health::PING {
                        crate::runtime_health::acknowledge_ping(crate::runtime_health::Loop::Hotkeys);
                    } else if message.message == WM_HOTKEY {
                        if let Some((action, _)) = HOTKEY_IDS
                            .iter()
                            .find(|(_, id)| *id == message.wParam.0 as i32)
                        {
                            let command = crate::runtime_health::command("hotkeys", HotkeyEvent::Trigger(*action));
                            crate::runtime_health::dispatch(&events, "hotkeys", command);
                        }
                    } else if message.message == APPLY_BINDINGS_MESSAGE {
                        if let Ok(Command::Apply(bindings, reply)) = command_rx.try_recv() {
                            unregister_all();
                            let result = if let Some(error) = register_all(&bindings) {
                                unregister_all();
                                let restore_error = register_all(&current);
                                Err(match restore_error {
                                    Some(restore) => format!("{error} Previous shortcuts could not all be restored: {restore}"),
                                    None => error,
                                })
                            } else {
                                current = bindings;
                                Ok(())
                            };
                            let _ = reply.send(result);
                        }
                    }
                }
                crate::runtime_health::hotkey_thread(0);
                unregister_all();
            })
            .map_err(|error| format!("Could not start Windows hotkey thread: {error}"))?;
        let thread_id = ready_rx
            .recv()
            .map_err(|_| "Hotkey thread did not start".to_string())?;
        Ok(Self {
            commands,
            thread_id,
            thread: Some(thread),
        })
    }

    pub fn apply(&self, settings: HotkeySettings) -> Result<(), String> {
        if let Some((left, right)) = settings.conflict() {
            return Err(format!("{} conflicts with {}", left.label(), right.label()));
        }
        for action in HotkeyAction::ALL {
            let binding = settings.binding(action);
            if binding.is_bound() && binding.virtual_key().is_none() {
                return Err(format!("Unsupported shortcut for {}", action.label()));
            }
        }
        let (reply, response) = mpsc::channel();
        self.commands
            .send(Command::Apply(settings, reply))
            .map_err(|_| "Hotkey registration thread stopped".to_string())?;
        unsafe { PostThreadMessageW(self.thread_id, APPLY_BINDINGS_MESSAGE, WPARAM(0), LPARAM(0)) }
            .map_err(|error| format!("Could not update Windows hotkeys: {error}"))?;
        response
            .recv()
            .map_err(|_| "Hotkey registration thread stopped".to_string())?
    }
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn register_all(settings: &HotkeySettings) -> Option<String> {
    let mut failures = Vec::new();
    for (action, id) in HOTKEY_IDS {
        let binding = settings.binding(action);
        if !binding.is_bound() {
            continue;
        }
        let Some(key) = binding.virtual_key() else {
            failures.push(format!("{}: unsupported key", action.label()));
            continue;
        };
        let modifiers = binding.modifiers;
        let mut win_modifiers = HOT_KEY_MODIFIERS(0) | MOD_NOREPEAT;
        if modifiers & 1 != 0 {
            win_modifiers |= MOD_ALT;
        }
        if modifiers & 2 != 0 {
            win_modifiers |= MOD_CONTROL;
        }
        if modifiers & 4 != 0 {
            win_modifiers |= MOD_SHIFT;
        }
        if modifiers & 8 != 0 {
            win_modifiers |= MOD_WIN;
        }
        if unsafe { RegisterHotKey(None, id, win_modifiers, key) }.is_err() {
            failures.push(format!(
                "{} ({}) is already registered or unavailable",
                action.label(),
                binding.display()
            ));
        }
    }
    (!failures.is_empty()).then(|| {
        format!(
            "Hotkey registration failed: {}. Choose another shortcut.",
            failures.join("; ")
        )
    })
}

fn unregister_all() {
    for (_, id) in HOTKEY_IDS {
        unsafe {
            let _ = UnregisterHotKey(None, id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_shortcut_conflicts_are_rejected() {
        let mut settings = HotkeySettings::default();
        settings.toggle_capture = settings.save_replay.clone();
        assert!(settings.conflict().is_some());
    }

    #[test]
    fn supported_keys_map_to_windows_virtual_keys() {
        assert_eq!(
            HotkeySettings::default().save_replay.virtual_key(),
            Some(b'S' as u32)
        );
        assert_eq!(
            HotkeySettings::default().toggle_capture.virtual_key(),
            Some(b'R' as u32)
        );
        assert_eq!(
            HotkeySettings::default().toggle_visibility.virtual_key(),
            Some(b'H' as u32)
        );
    }

    #[test]
    fn all_actions_can_be_unbound_without_conflicts() {
        let mut settings = HotkeySettings::default();
        for action in HotkeyAction::ALL {
            settings.set_binding(action, crate::settings::HotkeyBinding::unbound());
        }
        assert!(settings.conflict().is_none());
        for action in HotkeyAction::ALL {
            assert_eq!(settings.binding(action).display(), "");
            assert_eq!(settings.binding(action).virtual_key(), None);
        }
    }
}
