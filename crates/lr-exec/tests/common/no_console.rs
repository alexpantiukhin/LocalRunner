use super::helper::{helper_command, say, Helper};
use super::{base_env, step, workdir, Recorder};
use lr_abstractions::{stop_signal, JobSpec, ProcessRunner, Stop};
use lr_core::{JobId, JobState};
use lr_exec::{ExecRunner, SystemClock, SOFT_STOP_NOT_DELIVERED};
use std::sync::Arc;
use std::time::Duration;

#[cfg(windows)]
pub fn run_resend() -> ! {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let cmd = helper_command(&Helper::new("obey"));
        let mut spec = JobSpec::new(JobId("ncr".to_string()), 600, vec![step("s", &cmd, 300)]);
        spec.cwd = workdir("job");
        spec.env = base_env();
        let (clock, shared) = super::clock();
        let runner = ExecRunner::new(shared);
        let out = Recorder::new();
        let (handle, stop) = stop_signal();
        let o = out.clone();
        let task = tokio::spawn(async move { runner.run_job(spec, o.as_ref(), stop).await });
        let child = out.pid_of("child").await;
        handle.stop(Stop::Cancel);
        clock.wait_for_sleepers(3).await;
        attach_console_of(child);
        clock.advance(Duration::from_millis(500));
        out.wait_for("child-bye").await;
        unsafe {
            windows_sys::Win32::System::Console::FreeConsole();
        }
        let outcome = tokio::time::timeout(super::HANG, task)
            .await
            .unwrap()
            .unwrap();
        let got = out.text().contains("child-bye");
        report(&out, outcome.state, got);
    });
    std::process::exit(0);
}

#[cfg(windows)]
pub fn run_own_exit() -> ! {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let links = super::Links::new().await;
        let cmd = helper_command(&Helper::new("wait-gate").link(&links));
        let mut spec = JobSpec::new(JobId("nco".to_string()), 600, vec![step("s", &cmd, 300)]);
        spec.cwd = workdir("job");
        spec.env = base_env();
        let (clock, shared) = super::clock();
        let runner = ExecRunner::new(shared);
        let out = Recorder::new();
        let (handle, stop) = stop_signal();
        let o = out.clone();
        let task = tokio::spawn(async move { runner.run_job(spec, o.as_ref(), stop).await });
        let mut gate = links.next().await;
        handle.stop(Stop::Cancel);
        clock.wait_for_sleepers(3).await;
        gate.open().await;
        let outcome = tokio::time::timeout(super::HANG, task)
            .await
            .unwrap()
            .unwrap();
        report(&out, outcome.state, false);
    });
    std::process::exit(0);
}

fn report(out: &Recorder, state: JobState, got: bool) {
    let text = out.text();
    let reported = text.contains(SOFT_STOP_NOT_DELIVERED);
    let killed = text.contains("killed after the grace");
    say(&format!(
        "outcome={state:?} soft-not-delivered={reported} killed-note={killed} got-soft={got} report-end\n"
    ));
}

#[cfg(windows)]
fn attach_console_of(pid: u32) {
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
        STD_OUTPUT_HANDLE,
    };
    let std = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
    let saved = std.map(|which| unsafe { GetStdHandle(which) });
    assert_ne!(unsafe { AttachConsole(pid) }, 0, "no console of {pid}");
    for (which, handle) in std.into_iter().zip(saved) {
        unsafe {
            SetStdHandle(which, handle);
        }
    }
}

pub fn run(hosted: bool) -> ! {
    if hosted {
        let created = lr_exec::ensure_console().unwrap();
        say(&format!("console-created={created} console-end\n"));
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let cmd = helper_command(&Helper::new("ignore"));
        let mut spec = JobSpec::new(JobId("nc".to_string()), 600, vec![step("s", &cmd, 300)]);
        spec.cwd = workdir("job");
        spec.env = base_env();
        spec.cancel_grace = Duration::from_millis(300);
        let runner = ExecRunner::new(Arc::new(SystemClock));
        let out = Recorder::new();
        let (handle, stop) = stop_signal();
        let o = out.clone();
        let task = tokio::spawn(async move { runner.run_job(spec, o.as_ref(), stop).await });
        out.pid_of("child").await;
        handle.stop(Stop::Cancel);
        let outcome = tokio::time::timeout(super::HANG, task)
            .await
            .unwrap()
            .unwrap();
        let got = out.text().contains("got-soft-child");
        report(&out, outcome.state, got);
    });
    std::process::exit(0);
}
