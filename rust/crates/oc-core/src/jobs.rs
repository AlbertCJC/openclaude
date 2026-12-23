//! Background jobs — port of `lib/jobs.ts`: in-memory, ids are a never-reset
//! counter (`job1`, `job2`, …), output capped at 1 MB with the read cursor
//! clamped like `job.read = Math.min(job.read, job.out.length)`.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

struct Job {
    /// `None` when the shell itself failed to start: the job exists, already
    /// "exited", so reads report the error instead of an unknown id.
    child: Option<Arc<Mutex<Child>>>,
    out: Arc<Mutex<String>>,
    /// Byte cursor of how much has been handed to the model (main thread only,
    /// always taken under the map lock).
    read: usize,
    exit: Arc<Mutex<Option<i32>>>,
}

fn jobs() -> &'static Mutex<HashMap<String, Job>> {
    static JOBS: OnceLock<Mutex<HashMap<String, Job>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `cmd /C` on Windows, `sh -c` elsewhere, no console window (windowsHide).
pub(crate) fn shell_command(command: &str, cwd: &Path) -> Command {
    #[cfg(windows)]
    let mut c = {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(command);
        c
    };
    #[cfg(not(windows))]
    let mut c = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(command);
        c
    };
    c.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW, Node's windowsHide
    }
    c
}

/// Drain a pipe into the shared buffer, keeping the last 1,000,000 bytes at a
/// char boundary (TS slices the JS string to the last 1,000,000 units).
fn drain(mut pipe: impl Read, out: Arc<Mutex<String>>) {
    let mut buf = [0u8; 8192];
    loop {
        match pipe.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut g = lock(&out);
                g.push_str(&String::from_utf8_lossy(&buf[..n]));
                if g.len() > 1_000_000 {
                    let mut cut = g.len() - 1_000_000;
                    while cut < g.len() && !g.is_char_boundary(cut) {
                        cut += 1;
                    }
                    *g = g[cut..].to_string();
                }
            }
        }
    }
}

/// Start a background job; returns its id.
pub fn start_job(command: &str, cwd: &Path) -> String {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let id = format!("job{}", COUNTER.fetch_add(1, Ordering::SeqCst) + 1);

    let out = Arc::new(Mutex::new(String::new()));
    let exit = Arc::new(Mutex::new(None));
    let child = match shell_command(command, cwd).spawn() {
        Ok(mut c) => {
            let stdout = c.stdout.take();
            let stderr = c.stderr.take();
            if let Some(p) = stdout {
                let out = out.clone();
                std::thread::spawn(move || drain(p, out));
            }
            if let Some(p) = stderr {
                let out = out.clone();
                std::thread::spawn(move || drain(p, out));
            }
            Some(Arc::new(Mutex::new(c)))
        }
        Err(e) => {
            *lock(&out) = format!("{e}\n");
            *lock(&exit) = Some(-1);
            None
        }
    };

    if let Some(child) = &child {
        let child2 = child.clone();
        let exit2 = exit.clone();
        std::thread::spawn(move || loop {
            let status = {
                let mut g = child2.lock().unwrap_or_else(|e| e.into_inner());
                g.try_wait()
            };
            match status {
                Ok(Some(st)) => {
                    *lock(&exit2) = Some(st.code().unwrap_or(-1));
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => {
                    *lock(&exit2) = Some(-1);
                    break;
                }
            }
        });
    }

    lock(jobs()).insert(
        id.clone(),
        Job {
            child,
            out,
            read: 0,
            exit,
        },
    );
    id
}

/// Read the output a job produced since the last read, plus its status.
pub fn read_job(id: &str, filter: Option<&str>) -> Result<String, String> {
    let mut map = lock(jobs());
    let job = map.get_mut(id).ok_or_else(|| format!("No job {id}"))?;
    let out = lock(&job.out);
    let len = out.len();
    if job.read > len {
        job.read = len; // TS clamps the cursor when the buffer was trimmed
    }
    let mut text = out[job.read..].to_string();
    job.read = len;
    drop(out);

    if let Some(filter) = filter {
        let re = regex::RegexBuilder::new(filter)
            .case_insensitive(true)
            .build()
            .map_err(|e| e.to_string())?;
        text = text
            .split('\n')
            .filter(|l| re.is_match(l))
            .collect::<Vec<_>>()
            .join("\n");
    }
    let status = match *lock(&job.exit) {
        None => "running".to_string(),
        Some(code) => format!("exited {code}"),
    };
    Ok(format!("[{status}]\n{}", tail(&text, 20_000)))
}

/// End a shell command and everything it started. Killing only `cmd` would
/// leave its children running (and holding the output pipes open).
pub(crate) fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .status();
    }
    let _ = child.kill(); // already gone after a successful taskkill
}

/// Stop a background job.
pub fn kill_job(id: &str) -> Result<String, String> {
    let map = lock(jobs());
    let job = map.get(id).ok_or_else(|| format!("No job {id}"))?;
    if lock(&job.exit).is_none() {
        if let Some(child) = &job.child {
            kill_tree(&mut lock(child));
        }
    }
    Ok(format!("Killed {id}"))
}

/// Last `n` chars (JS `s.slice(-n)`).
fn tail(s: &str, n: usize) -> String {
    let total = s.chars().count();
    if total <= n {
        return s.to_string();
    }
    s.chars().skip(total - n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn wait_until(id: &str, filter: Option<&str>, ok: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let seen = read_job(id, filter).expect("known id");
            if ok(&seen) {
                return seen;
            }
            assert!(Instant::now() < deadline, "timeout: {seen}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// start -> output -> status -> filter -> kill: the bash_output surface.
    #[test]
    fn job_lifecycle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let id = start_job("echo job-output", dir.path());
        assert!(id.starts_with("job"));

        // The exit watcher and the pipe readers are asynchronous: poll.
        let seen = wait_until(&id, None, |s| s.starts_with("[exited"));
        assert!(seen.starts_with("[exited"), "{seen}");
        // Second read yields nothing new (the cursor advanced).
        let again = read_job(&id, None).expect("known id");
        assert!(again.ends_with('\n'), "{again}");
        assert!(
            !again.contains("job-output"),
            "the cursor already handed this output over"
        );

        // Case-insensitive line filter on a fresh job's two-line output.
        #[cfg(windows)]
        let cmd = "echo keep-this&echo line-dropped";
        #[cfg(not(windows))]
        let cmd = "echo keep-this; echo line-dropped";
        let id2 = start_job(cmd, dir.path());
        let filtered = wait_until(&id2, Some("KEEP-THIS"), |s| s.contains("keep-this"));
        assert!(filtered.contains("keep-this"), "{filtered}");
        assert!(
            !filtered.contains("line-dropped"),
            "filter applied: {filtered}"
        );
        assert!(read_job(&id2, Some("(")).is_err(), "bad regex surfaces");

        assert_eq!(kill_job(&id).expect("known id"), format!("Killed {id}"));
        assert!(read_job("job-nope", None).is_err());
        assert!(kill_job("job-nope").is_err());
    }

    /// A killed job stops running and reports a status.
    #[test]
    fn kill_stops_a_running_job() {
        let dir = tempfile::tempdir().expect("tempdir");
        #[cfg(windows)]
        let cmd = "ping -n 11 127.0.0.1 >nul";
        #[cfg(not(windows))]
        let cmd = "sleep 11";
        let id = start_job(cmd, dir.path());
        assert!(read_job(&id, None).unwrap().starts_with("[running]"));
        assert_eq!(kill_job(&id).unwrap(), format!("Killed {id}"));
        let seen = wait_until(&id, None, |s| s.starts_with("[exited"));
        assert!(seen.starts_with("[exited"), "{seen}");
    }
}
