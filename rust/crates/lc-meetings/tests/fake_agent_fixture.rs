#[path = "support/fake_agent.rs"]
mod fixture;

#[test]
fn fake_agent_is_buildable_and_reports_its_version() {
    let mut command = std::process::Command::new(fixture::fake_agent());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command
        .arg("--version")
        .output()
        .expect("run the compiled test agent");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim_end(),
        "lc-fake-agent 0.1.0"
    );
    assert!(output.stderr.is_empty());
}
