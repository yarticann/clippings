#![cfg_attr(
    all(target_os = "windows", not(feature = "console")),
    windows_subsystem = "windows"
)]

mod app;
mod branding;
#[allow(dead_code)]
mod capture;
mod clip_sound;
mod diagnostics_history;
mod displays;
mod hotkeys;
mod icons;
mod library;
#[path = "replay/microphone_monitor.rs"]
mod microphone_monitor;
mod native_drag;
mod palette;
#[allow(dead_code)]
mod paths;
#[allow(dead_code)]
mod replay;
mod runtime_health;
mod settings;
mod single_instance;
mod startup;
mod text_field;
mod theme;
mod tray;
mod tray_menu;
mod trim;
mod window_visibility;

fn report_startup_error(message: &str) {
    eprintln!("{message}");
    if let Ok(paths) = paths::PathPolicy::load_saved() {
        let _ = diagnostics_history::record(&paths, diagnostics_history::Severity::Error, message);
    }
}

fn main() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        report_startup_error(&format!("Application panic: {info}"));
        default_hook(info);
    }));
    let _instance = match single_instance::InstanceLock::acquire() {
        Ok(instance) => instance,
        Err(error) => {
            eprintln!("{error}");
            return;
        }
    };
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .thread_name(|index| format!("clippings-worker-{index}"))
        .build_global();
    let _health_monitor = match runtime_health::Monitor::start() {
        Ok(monitor) => Some(monitor),
        Err(error) => {
            eprintln!("Runtime health monitoring unavailable: {error}");
            None
        }
    };
    app::run();
}
