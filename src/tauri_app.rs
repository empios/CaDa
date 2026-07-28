use tauri::{
    GlobalShortcutManager, Manager, CustomMenuItem, SystemTray, SystemTrayMenu,
    SystemTrayMenuItem, SystemTrayEvent
};

#[tauri::command]
fn check_vfs_mounted() -> bool {
    std::path::Path::new("X:\\").exists()
}

pub fn run_tauri_app() -> Result<(), Box<dyn std::error::Error>> {
    let tray_menu = SystemTrayMenu::new()
        .add_item(CustomMenuItem::new("show".to_string(), "Pokaż Spotlight"))
        .add_native_item(SystemTrayMenuItem::Separator)
        .add_item(CustomMenuItem::new("quit".to_string(), "Zakończ CADA"));

    let tray_icon = tauri::Icon::Raw(include_bytes!("../icons/32x32.png").to_vec());
    let system_tray = SystemTray::new().with_icon(tray_icon).with_menu(tray_menu);

    tauri::Builder::default()
        .system_tray(system_tray)
        .on_system_tray_event(|app, event| {
            match event {
                SystemTrayEvent::MenuItemClick { id, .. } => {
                    match id.as_str() {
                        "show" => {
                            if let Some(window) = app.get_window("main") {
                                let _ = window.show();
                                let _ = window.set_focus();
                            }
                        }
                        "quit" => {
                            tracing::info!("Shutdown requested from tray icon. Terminating daemon...");
                            // First, call shutdown on the daemon
                            let client = reqwest::blocking::Client::new();
                            let _ = client.post("http://localhost:3000/api/shutdown").send();
                            
                            // Exit the GUI app
                            app.exit(0);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![check_vfs_mounted])
        .on_window_event(|event| {
            // macOS Spotlight style: Hide window immediately when it loses focus (Blur)
            if let tauri::WindowEvent::Focused(focused) = event.event() {
                if !focused {
                    let _ = event.window().hide();
                }
            }
        })
        .setup(|app| {
            let app_handle = app.handle();
            
            // Check if daemon is running on port 3000. If not, auto-spawn it!
            std::thread::spawn(move || {
                let client = reqwest::blocking::Client::new();
                let daemon_running = match client.get("http://localhost:3000/status").send() {
                    Ok(resp) => resp.status().is_success(),
                    Err(_) => false,
                };
                
                if !daemon_running {
                    tracing::info!("CADA Daemon not detected on port 3000. Auto-spawning daemon process...");
                    if let Ok(current_exe) = std::env::current_exe() {
                        let mut cmd = std::process::Command::new(current_exe);
                        // On Windows, hide the console window of the spawned daemon process
                        #[cfg(target_os = "windows")]
                        {
                            use std::os::windows::process::CommandExt;
                            // 0x08000000 = CREATE_NO_WINDOW
                            cmd.creation_flags(0x08000000);
                            
                            // Prepend WinFSP path to the spawned process PATH
                            let path_val = std::env::var("PATH").unwrap_or_default();
                            let winfsp_bin = "C:\\Program Files (x86)\\WinFsp\\bin";
                            cmd.env("PATH", format!("{};{}", winfsp_bin, path_val));
                            cmd.env("WinFspDir", "C:\\Program Files (x86)\\WinFsp");
                        }
                        
                        // We run with --daemon to start it as a daemon
                        cmd.arg("--daemon");
                        
                        if let Err(e) = cmd.spawn() {
                            tracing::error!("Failed to auto-spawn CADA Daemon process: {:?}", e);
                        } else {
                            tracing::info!("CADA Daemon process spawned successfully.");
                        }
                    }
                }
            });

            let mut shortcut_manager = app_handle.global_shortcut_manager();
            
            // Open DevTools in debug builds to diagnose JS errors
            #[cfg(debug_assertions)]
            {
                if let Some(window) = app_handle.get_window("main") {
                    window.open_devtools();
                }
            }
            
            // Register global hotkey: Ctrl+Alt+S to show/hide Spotlight search bar
            let shortcut_res = shortcut_manager.register("Ctrl+Alt+S", move || {
                if let Some(window) = app_handle.get_window("main") {
                    let is_visible = window.is_visible().unwrap_or(false);
                    if is_visible {
                        let _ = window.hide();
                    } else {
                        // Show and focus the Spotlight window
                        let _ = window.show();
                        let _ = window.set_focus();
                    }
                }
            });
            
            if let Err(e) = shortcut_res {
                tracing::error!("Failed to register global shortcut Ctrl+Alt+S: {:?}", e);
            }
            
            Ok(())
        })
        .run(tauri::generate_context!())
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;
        
    Ok(())
}
