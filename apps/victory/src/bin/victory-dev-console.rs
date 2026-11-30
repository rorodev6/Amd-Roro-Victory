#[cfg(windows)]
fn main() {
    if let Err(error) = run() {
        eprintln!("Developer console stopped: {error}");
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("The live developer console is available on Windows.");
}

#[cfg(windows)]
fn run() -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::OpenProcess;

    let mut args = std::env::args().skip(1);
    let mut log = None;
    let mut parent_pid = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--log-file" => log = args.next().map(std::path::PathBuf::from),
            "--parent-pid" => parent_pid = args.next().and_then(|value| value.parse::<u32>().ok()),
            _ => {}
        }
    }
    let log = log.ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing --log-file")
    })?;
    let parent_pid = parent_pid.ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing --parent-pid")
    })?;
    let parent = unsafe { OpenProcess(0x0010_0000, 0, parent_pid) };
    if parent.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let result = follow(&log, parent);
    unsafe { CloseHandle(parent) };
    result
}

#[cfg(windows)]
fn follow(
    path: &std::path::Path,
    parent: windows_sys::Win32::Foundation::HANDLE,
) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::time::Duration;
    use windows_sys::Win32::System::Threading::WaitForSingleObject;

    let mut file = std::fs::OpenOptions::new().read(true).open(path)?;
    let end = file.metadata()?.len();
    let start = end.saturating_sub(64 * 1024);
    file.seek(SeekFrom::Start(start))?;
    let mut initial = Vec::new();
    file.read_to_end(&mut initial)?;
    if start > 0 {
        if let Some(newline) = initial.iter().position(|byte| *byte == b'\n') {
            initial.drain(..=newline);
        }
    }

    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "VICTORY | Developer console")?;
    writeln!(stdout, "Log: {}", path.display())?;
    writeln!(
        stdout,
        "Following live output; closes when Victory exits.\r"
    )?;
    let mut pending = String::from_utf8_lossy(&initial).into_owned();
    print_lines(&mut stdout, &mut pending)?;
    let mut offset = file.stream_position()?;
    loop {
        if unsafe { WaitForSingleObject(parent, 0) } == 0 {
            break;
        }
        let current = file.metadata()?.len();
        if current > offset {
            file.seek(SeekFrom::Start(offset))?;
            let amount = (current - offset).min(1024 * 1024) as usize;
            let mut bytes = vec![0; amount];
            let read = file.read(&mut bytes)?;
            bytes.truncate(read);
            offset += read as u64;
            pending.push_str(&String::from_utf8_lossy(&bytes));
            print_lines(&mut stdout, &mut pending)?;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    if !pending.is_empty() {
        writeln!(stdout, "{}", pending.trim_end())?;
    }
    writeln!(stdout, "\rVictory has exited.")?;
    stdout.flush()
}

#[cfg(windows)]
fn print_lines(stdout: &mut impl std::io::Write, pending: &mut String) -> std::io::Result<()> {
    while let Some(end) = pending.find('\n') {
        let line = pending[..end].trim_end_matches('\r').to_owned();
        let rest = pending[end + 1..].to_owned();
        if line.contains("[ERROR]") || line.contains("[error]") {
            writeln!(stdout, "\x1b[91m{line}\x1b[0m")?;
        } else if line.contains("[WARN]") || line.contains("[warn]") {
            writeln!(stdout, "\x1b[93m{line}\x1b[0m")?;
        } else {
            writeln!(stdout, "{line}")?;
        }
        *pending = rest;
    }
    stdout.flush()
}
