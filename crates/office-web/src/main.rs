//! Native launcher for the viewer: `cargo run -p office-web -- [FILE]`.

#[cfg(not(target_arch = "wasm32"))]
fn main() -> eframe::Result<()> {
    use office_web::{Inbox, ViewerApp};

    let path = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    eframe::run_native(
        "rust-office viewer",
        eframe::NativeOptions::default(),
        Box::new(move |cc| {
            let mut app = ViewerApp::new(cc, Inbox::default());
            if let Some(path) = path {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                match std::fs::read(&path) {
                    Ok(bytes) => app.open_bytes(&name, bytes),
                    Err(err) => eprintln!("{}: {err}", path.display()),
                }
            }
            Ok(Box::new(app))
        }),
    )
}

#[cfg(target_arch = "wasm32")]
fn main() {}
