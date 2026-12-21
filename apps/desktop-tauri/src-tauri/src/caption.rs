use serde_json::{Value, json};

// Each open requests a fresh projection from the main window, even when no
// backend event follows it. A late write from an earlier open cannot win.
#[derive(Default)]
pub(super) struct CaptionFeed {
    pub visible: bool,
    pub epoch: u64,
    pub current: Value,
    watching: bool,
    revision: u64,
}

impl CaptionFeed {
    pub fn visibility(&self) -> Value {
        json!({"visible": self.visible, "epoch": self.epoch, "revision": self.revision})
    }

    pub fn transition(&mut self, visible: bool) -> Value {
        self.epoch += 1;
        self.visible = visible;
        self.revision = 0;
        self.watching = false;
        self.current = Value::Null;
        self.visibility()
    }

    pub fn replace(&mut self, mut value: Value) -> bool {
        let revision = value["captionRevision"].as_u64().unwrap_or_default();
        if !self.visible
            || value["captionEpoch"].as_u64() != Some(self.epoch)
            || revision <= self.revision
        {
            return false;
        }
        self.revision = revision;
        value["watching"] = json!(self.watching);
        self.current = value;
        true
    }

    pub fn watch(&mut self, enabled: bool) {
        self.watching = enabled;
        if self.current.is_object() {
            self.current["watching"] = json!(enabled);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_and_late_writes_cannot_replace_a_reopened_session() {
        let frame = |epoch, revision, session| json!({"captionEpoch":epoch,"captionRevision":revision,"session_id":session});
        let mut feed = CaptionFeed::default();
        assert!(!feed.replace(frame(0, 1, "A")));
        assert_eq!(feed.transition(true)["epoch"], 1);
        assert!(feed.replace(frame(1, 1, "A")));
        feed.watch(true);
        assert!(feed.replace(frame(1, 2, "A")));
        assert_eq!(feed.current["watching"], true);
        feed.transition(false);
        assert!(feed.current.is_null());
        assert!(!feed.replace(frame(1, 3, "A")));
        feed.transition(true);
        assert!(feed.replace(frame(3, 2, "B")));
        assert!(!feed.replace(frame(1, 4, "A")));
        assert!(!feed.replace(frame(3, 1, "A")));
        assert_eq!(feed.current["session_id"], "B");
        assert_eq!(feed.current["watching"], false);
    }
}
