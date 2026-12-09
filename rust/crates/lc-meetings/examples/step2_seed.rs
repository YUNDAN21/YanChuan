//! Create an empty Rust meeting for the Step 2 cross-data test.

use std::path::PathBuf;

use lc_meetings::MeetingStore;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(std::env::args_os().nth(1).ok_or("missing fixture root")?);
    // Only create fixtures in a fresh directory.
    std::fs::create_dir(&root)?;
    let meeting = MeetingStore::create(&root.join("data").join("meetings"), "首场会议")?;
    meeting.close()?;
    Ok(())
}
