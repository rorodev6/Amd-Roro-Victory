#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    if let Err(error) = launch() {
        let path = std::env::var_os("VICTORY_HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("logs")
            .join("window-launcher-error.txt");
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, format!("Could not start victory.exe: {error}\n"));
    }
}

fn launch() -> std::io::Result<()> {
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;

    let here = std::env::current_exe()?
        .parent()
        .map(std::path::Path::to_path_buf)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "launcher has no parent folder"))?;
    let game_runner = here.join("victory.exe");
    #[cfg(windows)]
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = std::process::Command::new(game_runner);
    command
        .args(std::env::args_os().skip(1))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    command.spawn().map(|_| ())
}
