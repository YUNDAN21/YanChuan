//! Resolve the same opt-in fixture from meetings, service and backend tests.
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

pub fn fake_agent() -> &'static std::path::Path {
    static BINARY: OnceLock<PathBuf> = OnceLock::new();
    BINARY.get_or_init(|| {
        let filename = format!("lc-fake-agent{}", std::env::consts::EXE_SUFFIX);
        if let Some(path) = std::env::var_os("LC_FAKE_AGENT_EXE") {
            let path = std::fs::canonicalize(path).expect("resolve LC_FAKE_AGENT_EXE");
            assert!(
                path.is_file(),
                "LC_FAKE_AGENT_EXE must name the test program"
            );
            assert_eq!(
                path.file_name().and_then(|name| name.to_str()),
                Some(filename.as_str())
            );
            return path;
        }

        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        // Build away from the parent Cargo invocation's target lock.
        let parent_target = std::env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| workspace.join("target"), |value| workspace.join(value));
        let target = parent_target.join("fake-agent-target");
        let mut cargo = Command::new(env!("CARGO"));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
            cargo.creation_flags(CREATE_NO_WINDOW);
        }
        let output = cargo
            .current_dir(workspace)
            .env("CARGO_BUILD_JOBS", "4")
            .args([
                "build",
                "-p",
                "lc-meetings",
                "--bin",
                "lc-fake-agent",
                "--features",
                "test-fixtures",
                "--locked",
                "--offline",
                "--target-dir",
            ])
            .arg(&target)
            .output()
            .expect("build the test agent");
        assert!(
            output.status.success(),
            "test agent build failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let binary = target.join("debug").join(filename);
        assert!(binary.is_file(), "missing test agent: {}", binary.display());
        binary
    })
}
