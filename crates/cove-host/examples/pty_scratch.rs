//! Throwaway check for the PTY (Task 4); deleted after it runs.
#![forbid(unsafe_code)]
use std::io::Read as _;
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    // Acts as cove-host's `pty-exec` when the PTY starts this program.
    if args.get(1).map(String::as_str) == Some("pty-exec") {
        let folder = PathBuf::from(args.get(3).cloned().unwrap_or_default());
        let shell = PathBuf::from(args.get(5).cloned().unwrap_or_default());
        eprintln!("{}", cove_host::terminal::pty_exec(&folder, &shell));
        return ExitCode::FAILURE;
    }
    let env = cove_host::envcap::capture_login_env().unwrap_or_default();
    let pty = match cove_host::terminal::Pty::spawn(std::path::Path::new("/tmp"), 80, 24, &env) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("spawn: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!("pid {} pgid {}", pty.pid(), pty.pgid());
    let mut reader = match pty.reader() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("reader: {e}");
            return ExitCode::FAILURE;
        }
    };
    let _ = pty.resize(100, 30);
    if let Err(e) = pty.write_all(b"tty; echo $$; pwd; stty size; echo $TERM $COLORTERM; exit 3\n") {
        eprintln!("write: {e}");
    }
    let mut out = Vec::new();
    let read = reader.read_to_end(&mut out);
    println!("read: {read:?}\n---\n{}\n---", String::from_utf8_lossy(&out));
    let mut status = None;
    for _ in 0..50 {
        status = pty.wait().ok().flatten();
        if status.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    println!("wait: {status:?}; again: {:?}", pty.wait());
    ExitCode::SUCCESS
}
