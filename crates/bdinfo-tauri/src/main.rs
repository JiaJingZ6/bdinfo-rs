//! `bdinfo-tauri` — the native desktop shell for BDInfo.
//!
//! The window loads the page in `bdinfo-gui/assets` and exposes
//! [`bdinfo_gui::state::App`] through Tauri commands. The page calls commands
//! through the injected `window.__TAURI__`; there is no port to listen on and
//! no browser tab.
//!
//! ```text
//! bdinfo-tauri "D:\Discs\Some Movie"     # open the disc in the window
//! bdinfo-tauri                           # start empty, choose a folder in the UI
//! ```

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs;
use std::process::ExitCode;
use std::sync::Arc;

use bdinfo_gui::state::{self, App, VERSION};
use tauri::{State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;

mod picker;

const USAGE: &str = "\
USAGE:
    bdinfo-tauri [DISC-PATH]

ARGS:
    <DISC-PATH>    A folder that contains BDMV, or a path inside one

OPTIONS:
    -h, --help     Show this help
    -V, --version  Show the version";

/// The backend shared by every command.
struct Backend(Arc<App>);

#[tauri::command]
fn get_state(backend: State<'_, Backend>) -> String {
    backend.0.state_json()
}

#[tauri::command(async)]
fn open_disc(backend: State<'_, Backend>, path: String) -> Result<String, String> {
    backend.0.open(&path)?;
    Ok(backend.0.state_json())
}

#[tauri::command(async)]
fn start_scan(backend: State<'_, Backend>, playlists: Vec<String>) -> Result<String, String> {
    backend.0.start_scan(playlists)?;
    Ok(backend.0.state_json())
}

#[tauri::command]
fn cancel_scan(backend: State<'_, Backend>) -> String {
    backend.0.cancel_scan();
    backend.0.state_json()
}

#[tauri::command(async)]
fn apply_settings(
    backend: State<'_, Backend>,
    params: Vec<(String, String)>,
) -> Result<String, String> {
    backend.0.apply_settings(&params)?;
    Ok(backend.0.state_json())
}

#[tauri::command(async)]
fn report(backend: State<'_, Backend>, playlists: Vec<String>) -> Result<String, String> {
    backend.0.report(&playlists)
}

#[tauri::command(async)]
fn browse(path: Option<String>) -> Result<String, String> {
    state::browse(path.as_deref()).map(|document| document.render())
}

/// Open the OS shell browser and return a folder or `.iso` path.
///
/// Runs on its own thread because the shell dialog needs a single-threaded
/// COM apartment and blocks until the person picks something. `None` means
/// the dialog was cancelled or is unavailable on this platform.
#[tauri::command(async)]
fn pick_source() -> Option<String> {
    std::thread::spawn(picker::browse).join().ok().flatten()
}

/// Ask where to put the report, then write it there.
///
/// The page cannot use an `<a download>` under the desktop webview reliably,
/// so saving goes through the native dialog instead. Returns the chosen path,
/// or `None` when the person cancels.
#[tauri::command]
async fn save_report(
    app: tauri::AppHandle,
    name: String,
    text: String,
) -> Result<Option<String>, String> {
    let Some(target) = app
        .dialog()
        .file()
        .set_title("Save report")
        .set_file_name(&name)
        .blocking_save_file()
    else {
        return Ok(None);
    };
    let path = target.into_path().map_err(|error| error.to_string())?;
    fs::write(&path, text)
        .map_err(|error| format!("Could not save to {}: {error}", path.display()))?;
    Ok(Some(path.display().to_string()))
}

fn main() -> ExitCode {
    let mut path: Option<String> = None;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "-V" | "--version" => {
                println!("bdinfo-tauri {VERSION}");
                return ExitCode::SUCCESS;
            }
            other if other.starts_with('-') => {
                eprintln!("bdinfo-tauri: unknown option {other}\n\n{USAGE}");
                return ExitCode::from(2);
            }
            other => {
                if path.is_some() {
                    eprintln!("bdinfo-tauri: only one disc path may be given");
                    return ExitCode::from(2);
                }
                path = Some(other.to_string());
            }
        }
    }

    let app = Arc::new(App::new());
    if let Some(path) = &path {
        if let Err(message) = app.open(path) {
            // Keep the window usable: show the path and the reason inline.
            app.set_startup_problem(path, message);
        }
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Backend(app))
        .setup(|app| {
            let window =
                WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                    .title("BDInfo")
                    .inner_size(1160.0, 1100.0)
                    .min_inner_size(880.0, 600.0)
                    .center();

            // Debug builds only: let the UI tests attach a DevTools protocol
            // client to the webview. Release builds ignore the variable.
            #[cfg(debug_assertions)]
            let window = match std::env::var("BDINFO_WEBVIEW_ARGS") {
                Ok(args) => window.additional_browser_args(&args),
                Err(_) => window,
            };

            window.build()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            open_disc,
            start_scan,
            cancel_scan,
            apply_settings,
            report,
            browse,
            pick_source,
            save_report
        ])
        .run(tauri::generate_context!())
        .expect("BDInfo failed to start");

    ExitCode::SUCCESS
}
