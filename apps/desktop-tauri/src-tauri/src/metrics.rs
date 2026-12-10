use serde_json::json;
use std::{
    collections::HashSet,
    io::Write,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

pub struct Metrics {
    created: SystemTime,
    stages: Mutex<HashSet<String>>,
}
impl Metrics {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            created: process_created()?,
            stages: Mutex::new(HashSet::new()),
        })
    }
    pub fn record(&self, stage: &str) {
        let mut stages = self.stages.lock().unwrap();
        if !stages.insert(stage.to_owned()) {
            return;
        }
        if let Some(path) = std::env::var_os("YANCHUAN_STARTUP_TRACE")
            && let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
        {
            let seconds = SystemTime::now()
                .duration_since(self.created)
                .unwrap_or_default()
                .as_secs_f64();
            let _ = writeln!(
                file,
                "{}",
                json!({"stage":stage, "seconds":seconds, "pid":std::process::id()})
            );
        }
    }
}
#[cfg(windows)]
fn process_created() -> Result<SystemTime, String> {
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn GetProcessTimes(
            process: *mut std::ffi::c_void,
            created: *mut FileTime,
            exited: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }
    let (mut created, mut exited, mut kernel, mut user) = (
        FileTime::default(),
        FileTime::default(),
        FileTime::default(),
        FileTime::default(),
    );
    // FILETIME counts 100 ns intervals from 1601-01-01 UTC.
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(format!(
            "读取进程创建时间失败：{}",
            std::io::Error::last_os_error()
        ));
    }
    let ticks = ((created.high as u64) << 32) | created.low as u64;
    Ok(UNIX_EPOCH + std::time::Duration::from_nanos((ticks - 116444736000000000) * 100))
}
#[cfg(not(windows))]
fn process_created() -> Result<SystemTime, String> {
    Ok(SystemTime::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn os_creation_precedes_current_time() {
        assert!(
            SystemTime::now()
                .duration_since(process_created().unwrap())
                .unwrap()
                .as_secs_f64()
                >= 0.0
        );
    }
}
