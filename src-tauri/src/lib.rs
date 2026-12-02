mod autostart;
mod commands;
mod config;
#[cfg(target_os = "windows")]
mod notification_click;
mod policy;
mod printing;
mod server;
mod ups;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use tauri::{Emitter, Manager};

pub struct AppState {
    pub config: RwLock<config::AppConfig>,
    pub print_jobs: RwLock<Vec<server::PrintJob>>,
    pub shown_problems: std::sync::Mutex<server::ShownProblems>,
    pub server_handle: tokio::sync::Mutex<Option<server::ServerHandle>>,
    pub server_status: RwLock<server::ServerStatus>,
    pub ups_status: RwLock<server::ServerStatus>,
    pub app_handle: tauri::AppHandle,
}

/// The only writer of `server_status`. A repeat of the stored status does nothing,
/// so the retry loop can call this on every attempt.
pub fn set_server_status(state: &AppState, status: server::ServerStatus) {
    {
        let mut current = state
            .server_status
            .write()
            .unwrap_or_else(|err| err.into_inner());
        if *current == status {
            return;
        }
        *current = status.clone();
    }

    match &status {
        server::ServerStatus::Serving => log::info!("Serving print jobs on this PC"),
        server::ServerStatus::Standby => {
            log::info!("Standing by; another user's Dazzle is serving this PC")
        }
        server::ServerStatus::Failed { error } => log::error!("{error}"),
        server::ServerStatus::Starting => {}
    }

    let _ = state.app_handle.emit("server-status", &status);
    update_tray_status(&state.app_handle, &status);

    if let server::ServerStatus::Failed { error } = &status {
        use tauri_plugin_notification::NotificationExt;
        let _ = state
            .app_handle
            .notification()
            .builder()
            .title("Dazzle can't print")
            .body(error)
            .show();
    }
}

/// The only writer of `ups_status`. Any PC with UPS's own app has this port taken,
/// so a change shows in the window only: no tray badge and no notification.
pub fn set_ups_status(state: &AppState, status: server::ServerStatus) {
    {
        let mut current = state
            .ups_status
            .write()
            .unwrap_or_else(|err| err.into_inner());
        if *current == status {
            return;
        }
        *current = status.clone();
    }

    match &status {
        server::ServerStatus::Serving => log::info!("Answering ups.com on port {}", ups::PORT),
        server::ServerStatus::Standby => {
            log::info!("Another user's Dazzle answers ups.com on this PC")
        }
        server::ServerStatus::Failed { error } => {
            log::warn!("ups.com labels do not print through Dazzle: {error}")
        }
        server::ServerStatus::Starting => {}
    }

    let _ = state.app_handle.emit("ups-status", &status);
}

pub async fn restart_server(state: &Arc<AppState>) {
    let mut handle_guard = state.server_handle.lock().await;

    if let Some(h) = handle_guard.take() {
        h.shutdown().await;
    }

    *handle_guard = Some(server::start(state.clone()));
}

const BADGE_RADIUS_FRAC: f64 = 0.20;
const BADGE_RADIUS_MIN: f64 = 3.0;
const BORDER_WIDTH_FRAC: f64 = 0.04;
const BORDER_WIDTH_MIN: f64 = 1.0;
const BADGE_MARGIN_FRAC: f64 = 0.05;
const COLOR_RUNNING: (u8, u8, u8) = (76, 175, 80);
const COLOR_STOPPED: (u8, u8, u8) = (244, 67, 54);
const COLOR_BORDER: (u8, u8, u8) = (255, 255, 255);

/// Create a copy of the base icon with a colored status badge in the bottom-right corner.
fn create_status_icon(
    base: &tauri::image::Image<'_>,
    running: bool,
) -> tauri::image::Image<'static> {
    let width = base.width();
    let height = base.height();
    let mut rgba = base.rgba().to_vec();

    let size = width.min(height) as f64;
    let badge_r = (size * BADGE_RADIUS_FRAC).max(BADGE_RADIUS_MIN);
    let border_w = (size * BORDER_WIDTH_FRAC).max(BORDER_WIDTH_MIN);
    let total_r = badge_r + border_w;
    let margin = size * BADGE_MARGIN_FRAC;
    let cx = width as f64 - total_r - margin;
    let cy = height as f64 - total_r - margin;

    let fill = if running {
        COLOR_RUNNING
    } else {
        COLOR_STOPPED
    };

    for y in 0..height {
        for x in 0..width {
            let dx = x as f64 + 0.5 - cx;
            let dy = y as f64 + 0.5 - cy;
            let dist = (dx * dx + dy * dy).sqrt();

            if dist <= total_r + 0.5 {
                let idx = ((y * width + x) * 4) as usize;
                let aa = (total_r + 0.5 - dist).clamp(0.0, 1.0);

                let (r, g, b) = if dist <= badge_r { fill } else { COLOR_BORDER };

                // Alpha-composite badge over existing pixel
                let src_a = aa;
                let dst_a = rgba[idx + 3] as f64 / 255.0;
                let out_a = src_a + dst_a * (1.0 - src_a);

                if out_a > 0.0 {
                    let blend = |src_c: u8, dst_c: u8| {
                        ((src_c as f64 * src_a + dst_c as f64 * dst_a * (1.0 - src_a)) / out_a)
                            as u8
                    };
                    rgba[idx] = blend(r, rgba[idx]);
                    rgba[idx + 1] = blend(g, rgba[idx + 1]);
                    rgba[idx + 2] = blend(b, rgba[idx + 2]);
                    rgba[idx + 3] = (out_a * 255.0) as u8;
                }
            }
        }
    }

    tauri::image::Image::new_owned(rgba, width, height)
}

fn update_tray_status(app: &tauri::AppHandle, status: &server::ServerStatus) {
    let running = matches!(
        status,
        server::ServerStatus::Serving | server::ServerStatus::Standby
    );
    let tooltip = match status {
        server::ServerStatus::Starting => "Dazzle — Starting…".to_string(),
        server::ServerStatus::Serving => "Dazzle — Server running".to_string(),
        server::ServerStatus::Standby => {
            "Dazzle — Standing by. Another user's Dazzle is printing for this PC".to_string()
        }
        server::ServerStatus::Failed { error } => format!("Dazzle — Not printing: {error}"),
    };

    if let Some(tray) = app.tray_by_id("main-tray") {
        if let Some(base_icon) = app.default_window_icon() {
            let icon = create_status_icon(base_icon, running);
            let _ = tray.set_icon(Some(icon));
        }
        let _ = tray.set_tooltip(Some(tooltip));
    }
}

fn setup_tray(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let show = MenuItem::with_id(app, "show", "Show / Hide", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &quit])?;

    // Start with a red badge. It turns green when a Dazzle serves this PC.
    let icon = app
        .default_window_icon()
        .map(|base| create_status_icon(base, false))
        .unwrap();

    TrayIconBuilder::with_id("main-tray")
        .icon(icon)
        .tooltip("Dazzle — Starting…")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => toggle_window(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_window(tray.app_handle());
            }
        })
        .build(app)?;

    Ok(())
}

fn show_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn toggle_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        if window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(false) {
            let _ = window.hide();
        } else {
            show_window(app);
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            // A PC can have both the per-user and the all-users login entry. The
            // second launch at sign-in passes --hidden and must not open the window.
            if args.iter().any(|arg| arg == "--hidden") {
                return;
            }
            show_window(app);
        }))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_os::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(
            tauri_plugin_log::Builder::default()
                .level(if cfg!(debug_assertions) {
                    log::LevelFilter::Debug
                } else {
                    log::LevelFilter::Info
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            commands::list_printers,
            commands::get_config,
            commands::set_config,
            commands::get_print_jobs,
            commands::get_server_status,
            commands::get_ups_status,
            commands::restart_server,
            commands::get_autostart,
            commands::set_autostart,
            commands::get_printer_choice,
        ])
        .setup(|app| {
            let cfg = config::load();

            // On Windows, always start hidden (runs as a background service).
            // On macOS/Linux, hide only when launched with --hidden (autostart via system mechanism).
            let hidden = if cfg!(target_os = "windows") {
                true
            } else {
                std::env::args().any(|a| a == "--hidden")
            };
            if hidden {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.hide();
                }
            }

            let state = Arc::new(AppState {
                config: RwLock::new(cfg),
                print_jobs: RwLock::new(Vec::new()),
                shown_problems: std::sync::Mutex::new(server::ShownProblems::default()),
                server_handle: tokio::sync::Mutex::new(None),
                server_status: RwLock::new(server::ServerStatus::Starting),
                ups_status: RwLock::new(server::ServerStatus::Starting),
                app_handle: app.handle().clone(),
            });

            app.manage(state.clone());

            // Dazzle's window starts hidden on Windows, so a click on a notification opens it.
            #[cfg(target_os = "windows")]
            if let Err(error) = notification_click::register(app.handle()) {
                log::warn!("A click on a notification will not open the window: {error}");
            }

            setup_tray(app)?;

            tauri::async_runtime::spawn(async move {
                restart_server(&state).await;
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                static NOTIFIED: AtomicBool = AtomicBool::new(false);

                api.prevent_close();
                let _ = window.hide();

                // Show a one-time notification so the user knows we're still running
                if !NOTIFIED.swap(true, Ordering::Relaxed) {
                    use tauri_plugin_notification::NotificationExt;
                    let _ = window
                        .app_handle()
                        .notification()
                        .builder()
                        .title("Dazzle is still running")
                        .body("The print server is running in the background. Right-click the tray icon to quit.")
                        .show();
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
