use std::{
    ffi::OsString,
    fs,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(crate) struct WorkerMessages {
    pub create_dir: &'static str,
    pub spawn: &'static str,
    pub timeout: &'static str,
    pub cancelled: &'static str,
    pub failed: &'static str,
    pub invalid_response: &'static str,
}

pub(crate) fn run_worker<T>(
    prefix: &str,
    worker_flag: &str,
    args: &[OsString],
    timeout: Duration,
    cancel: Option<&dyn Fn() -> bool>,
    messages: WorkerMessages,
    parse: impl FnOnce(&str) -> Result<T, String>,
) -> Result<T, String> {
    let temporary = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir()
        .map_err(|error| format_error(messages.create_dir, error))?;
    let result_path = temporary.path().join("result");
    let mut command = Command::new(std::env::current_exe().map_err(|error| error.to_string())?);
    command
        .arg(worker_flag)
        .args(args)
        .arg(&result_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| format_error(messages.spawn, error))?;
    let start = Instant::now();
    let status = loop {
        if cancel.is_some_and(|cancel| cancel()) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(messages.cancelled.to_owned());
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(messages.timeout.to_owned());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.to_string());
            }
        }
    };
    let data = fs::read_to_string(&result_path).unwrap_or_default();
    let (kind, value) = data.split_once('\n').unwrap_or((data.as_str(), ""));
    match (kind, status.success()) {
        ("ok", true) => parse(value),
        ("error", _) if !value.is_empty() => Err(value.to_owned()),
        (_, false) => Err(format_status(messages.failed, status)),
        _ => Err(messages.invalid_response.to_owned()),
    }
}

fn format_error(template: &'static str, error: impl std::fmt::Display + std::fmt::Debug) -> String {
    formatx::formatx!(template, error = error).unwrap_or_else(|_| template.to_owned())
}

fn format_status(template: &'static str, status: std::process::ExitStatus) -> String {
    formatx::formatx!(template, status = status).unwrap_or_else(|_| template.to_owned())
}
