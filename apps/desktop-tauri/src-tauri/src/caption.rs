use serde_json::{Value, json};
use tokio::sync::{Mutex, MutexGuard};

// Keep the session guard until the window has also been hidden. The feed
// mutex is never held over an await, so caption updates may continue.
pub(super) async fn begin_close<'a, F>(
    gate: &'a Mutex<()>,
    feed: &std::sync::Mutex<CaptionFeed>,
    call: impl FnMut(&'static str, Value) -> F,
    exited: impl std::future::Future<Output = bool>,
) -> Result<Option<MutexGuard<'a, ()>>, String>
where
    F: std::future::Future<Output = Result<Value, String>>,
{
    let guard = gate.lock().await;
    if !feed.lock().unwrap().visible {
        return Ok(None);
    }
    if let Err(error) = stop_standalone(call).await
        && !exited.await
    {
        return Err(error);
    }
    Ok(Some(guard))
}

async fn stop_standalone<F>(mut call: impl FnMut(&'static str, Value) -> F) -> Result<(), String>
where
    F: std::future::Future<Output = Result<Value, String>>,
{
    let snapshot = call("snapshot", json!({})).await?;
    if snapshot["active"] == true
        && snapshot["mode"] == "captions"
        && snapshot["state"] != "draining"
    {
        let id = snapshot["session_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("无法确认字幕会话，请重试。")?;
        if call("session.stop", json!({"session_id": id})).await? != true {
            return Err("字幕未停止，请重试。".into());
        }
    }
    Ok(())
}

// Each open requests a fresh projection from the main window, even when no
// backend event follows it. A late write from an earlier open cannot win.
#[derive(Default)]
pub(super) struct CaptionFeed {
    pub visible: bool,
    pub history: bool,
    pub view: u64,
    pub epoch: u64,
    pub current: Value,
    watching: bool,
    revision: u64,
}

impl CaptionFeed {
    pub fn visibility(&self) -> Value {
        json!({"visible": self.visible, "epoch": self.epoch, "revision": self.revision, "history":self.history, "view":self.view})
    }

    pub fn transition(&mut self, visible: bool) -> Value {
        self.epoch += 1;
        self.visible = visible;
        self.history = false;
        self.view = 0;
        self.revision = 0;
        self.watching = false;
        self.current = Value::Null;
        self.visibility()
    }

    pub fn replace(&mut self, mut value: Value) -> bool {
        let revision = value["captionRevision"].as_u64().unwrap_or_default();
        if !self.visible
            || value["captionEpoch"].as_u64() != Some(self.epoch)
            || value["captionView"].as_u64().unwrap_or_default() != self.view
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

    #[tokio::test]
    async fn close_scopes_stop_to_standalone_session_and_propagates_failure() {
        let gate = Mutex::new(());
        let feed = std::sync::Mutex::new(CaptionFeed::default());
        feed.lock().unwrap().transition(true);
        let starting = gate.lock().await;
        let mut calls = vec![];
        {
            let close = begin_close(&gate, &feed, |method, params| {
                calls.push(method);
                std::future::ready(Ok(match method {
                    "snapshot" => json!({"active":true,"mode":"captions","session_id":"late"}),
                    "session.stop" => {
                        assert_eq!(params["session_id"], "late");
                        json!(true)
                    }
                    _ => unreachable!(),
                }))
            }, std::future::ready(false));
            tokio::pin!(close);
            tokio::select! {
                biased;
                _ = &mut close => panic!("closed before start returned"),
                _ = std::future::ready(()) => {}
            }
            drop(starting);
            let _guard = close.await.unwrap().unwrap();
            assert!(gate.try_lock().is_err());
            assert!(feed.lock().unwrap().current.is_null());
            feed.lock().unwrap().transition(false);
        }
        assert_eq!(calls, ["snapshot", "session.stop"]);
        assert!(
            begin_close(&gate, &feed, |_, _| std::future::ready(
                Err("closed".into())
            ), std::future::ready(false))
            .await
            .unwrap()
            .is_none()
        );
        feed.lock().unwrap().transition(true);
        for exited in [false, true] {
            for failure in ["snapshot", "session.stop"] {
                let result = begin_close(
                    &gate,
                    &feed,
                    |method, _| {
                        std::future::ready(if method == failure {
                            Err("connection lost".into())
                        } else {
                            Ok(json!({"active":true,"mode":"captions","session_id":"late"}))
                        })
                    },
                    std::future::ready(exited),
                ).await;
                assert_eq!(result.is_ok(), exited);
            }
        }
        for (mode, fail) in [("meeting", false), ("captions", true), ("captions", false)] {
            let mut stops = 0;
            let result = stop_standalone(|method, params| {
                std::future::ready(match method {
                    "snapshot" => Ok(json!({"active":true,"mode":mode,"session_id":"new"})),
                    "session.stop" => {
                        assert_eq!(params["session_id"], "new");
                        stops += 1;
                        if fail {
                            Err("failed".into())
                        } else {
                            Ok(json!(true))
                        }
                    }
                    _ => unreachable!(),
                })
            })
            .await;
            assert_eq!(result.is_err(), fail);
            assert_eq!(stops, usize::from(mode == "captions"));
        }
    }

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
        feed.view = 1;
        assert!(!feed.replace(frame(3, 3, "B")));
        let mut expanded = frame(3, 4, "B");
        expanded["captionView"] = json!(1);
        assert!(feed.replace(expanded));
        assert_eq!(feed.current["watching"], false);
    }
}
