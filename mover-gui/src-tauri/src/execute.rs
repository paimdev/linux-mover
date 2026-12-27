use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use mover_core::logging::LogEvent;
use mover_core::plan::MigrationPlan;
use serde::Serialize;
use tauri::{AppHandle, Emitter};

#[derive(Serialize, Clone)]
pub struct ExecutionOutcome {
    pub log_path: String,
}

/// Locates the `mover-cli` binary next to the running `mover-gui` one.
/// Holds for dev builds (cargo places every workspace binary in the same
/// `target/debug` dir) and for a packaged build as long as it's shipped as a
/// sibling binary; bundling it as a proper Tauri sidecar is a packaging
/// concern for later, not addressed here.
fn mover_cli_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("failed to locate the running executable: {e}"))?;
    let dir = exe.parent().ok_or("running executable has no parent directory")?;
    let candidate = dir.join("mover-cli");
    if !candidate.exists() {
        return Err(format!(
            "mover-cli not found next to mover-gui at {} — build the workspace first",
            candidate.display()
        ));
    }
    Ok(candidate)
}

/// Computed by this unprivileged process *before* escalating, per the
/// project's safety model: paths handed to the privileged child must be
/// absolute and never rely on environment pkexec may strip.
fn log_directory() -> Result<PathBuf, String> {
    let home = std::env::var("HOME").map_err(|_| "HOME is not set".to_string())?;
    Ok(PathBuf::from(home).join(".local/share/linux-mover/logs"))
}

/// Spawns `pkexec mover-cli execute --yes ...` for the given plan and streams
/// its NDJSON stdout to the frontend as `migration-log` events in real time.
/// This is the only privilege-escalated path in the whole GUI — every other
/// command in this crate is read-only/dry-run and runs unprivileged.
#[tauri::command]
pub fn execute_migration_plan(app: AppHandle, plan: MigrationPlan, confirm_device: String) -> Result<ExecutionOutcome, String> {
    if confirm_device != plan.destination_disk_path {
        return Err(format!(
            "confirmation {confirm_device:?} does not match the plan's destination disk {:?} — refusing to execute",
            plan.destination_disk_path
        ));
    }

    let cli_path = mover_cli_path()?;

    let plan_path = std::env::temp_dir().join(format!("linux-mover-plan-{}.json", std::process::id()));
    let plan_json = serde_json::to_string(&plan).map_err(|e| e.to_string())?;
    std::fs::write(&plan_path, plan_json).map_err(|e| format!("failed to write plan file: {e}"))?;

    let log_dir = log_directory()?;
    std::fs::create_dir_all(&log_dir).map_err(|e| format!("failed to create log directory: {e}"))?;
    let log_path = log_dir.join(format!("migration-{}.log", chrono::Utc::now().format("%Y%m%d-%H%M%S")));

    let result = run_and_stream(&app, &cli_path, &plan_path, &confirm_device, &log_path);
    let _ = std::fs::remove_file(&plan_path);
    result.map(|()| ExecutionOutcome {
        log_path: log_path.display().to_string(),
    })
}

fn run_and_stream(
    app: &AppHandle,
    cli_path: &PathBuf,
    plan_path: &PathBuf,
    confirm_device: &str,
    log_path: &PathBuf,
) -> Result<(), String> {
    let mut child = Command::new("pkexec")
        .arg(cli_path)
        .arg("execute")
        .arg("--plan")
        .arg(plan_path)
        .arg("--yes")
        .arg("--confirm-device")
        .arg(confirm_device)
        .arg("--log")
        .arg(log_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to launch pkexec: {e}"))?;

    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");

    let app_for_stdout = app.clone();
    let stdout_handle = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            match serde_json::from_str::<LogEvent>(&line) {
                Ok(event) => {
                    let _ = app_for_stdout.emit("migration-log", event);
                }
                Err(_) => {
                    let _ = app_for_stdout.emit("migration-log-raw", line);
                }
            }
        }
    });

    let stderr_text = Arc::new(Mutex::new(String::new()));
    let stderr_text_for_thread = Arc::clone(&stderr_text);
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = String::new();
        let mut stderr = stderr;
        let _ = stderr.read_to_string(&mut buf);
        *stderr_text_for_thread.lock().unwrap() = buf;
    });

    let status = child.wait().map_err(|e| format!("failed to wait on mover-cli: {e}"))?;
    stdout_handle.join().ok();
    stderr_handle.join().ok();

    if status.success() {
        Ok(())
    } else {
        let stderr_text = stderr_text.lock().unwrap().clone();
        Err(format!(
            "mover-cli exited with {status}.{}",
            if stderr_text.trim().is_empty() {
                String::new()
            } else {
                format!(" {}", stderr_text.trim())
            }
        ))
    }
}
