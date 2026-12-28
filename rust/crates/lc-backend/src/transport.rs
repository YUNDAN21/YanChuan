use std::io::{self, BufRead, Write};
use std::num::NonZeroU64;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{
    Receiver, RecvTimeoutError, Sender, bounded, never, select_biased, unbounded,
};
use lc_service::{EventObserver, Result, ServiceError, ServiceEvent, ServiceFacade};
use serde_json::Value;

use crate::diagnostics::error;
use crate::{Event, Request, Response, Router, WireError};

enum Outgoing {
    Response(Response),
    Event(Event),
    Finish,
}

/// Run the protocol with a factory that can publish events from service construction onward.
/// The reader may be left blocked in the supplied input after shutdown. It retains only input
/// and its channel, so a process can exit even when the parent keeps its input pipe open.
pub fn serve(
    input: impl BufRead + Send + 'static,
    output: impl Write + Send + 'static,
    factory: impl FnOnce(Arc<EventObserver>) -> Result<Arc<dyn ServiceFacade>>,
) -> Result<()> {
    serve_with_meeting_repeats(input, output, None, factory)
}

/// Serve JSONL with a limit on sequential verification meetings.
pub fn serve_with_meeting_repeats(
    input: impl BufRead + Send + 'static,
    output: impl Write + Send + 'static,
    repeats: Option<NonZeroU64>,
    factory: impl FnOnce(Arc<EventObserver>) -> Result<Arc<dyn ServiceFacade>>,
) -> Result<()> {
    let (outgoing, messages) = unbounded();
    let (notify_finished, meeting_finished) = unbounded();
    let mut repeat = RepeatMeetings {
        remaining: repeats.map(NonZeroU64::get),
        finished: if repeats.is_none() {
            never()
        } else {
            meeting_finished
        },
        pending: None,
    };
    let (loss, output_lost) = bounded(1);
    let (stopped, capture_stopped) = bounded::<()>(0);
    let (finished, writer_finished) = bounded::<()>(0);
    let broken = Arc::new(AtomicBool::new(false));
    let observer: Arc<EventObserver> = {
        let outgoing = outgoing.clone();
        let broken = broken.clone();
        Arc::new(move |event| {
            if !broken.load(Ordering::Acquire) {
                let notify = repeats.is_some().then_some(&notify_finished);
                forward_event(event, notify, |event| {
                    let _ = outgoing.send(Outgoing::Event(event));
                });
            }
        })
    };
    let service = factory(observer)?;
    let writer = thread::Builder::new()
        .name("protocol-writer".into())
        .spawn({
            let service = service.clone();
            let broken = broken.clone();
            move || {
                let written = catch_unwind(AssertUnwindSafe(|| {
                    write_lines(output, &messages, &*service)
                }));
                if !matches!(written, Ok(Ok(()))) {
                    broken.store(true, Ordering::Release);
                    let _ = loss.send(());
                    cancel_queries(&*service);
                    error("Protocol output closed; stopping capture");
                    if !matches!(
                        catch_unwind(AssertUnwindSafe(|| service.stop(false))),
                        Ok(Ok(()))
                    ) {
                        error("Stopping after output loss failed");
                    }
                    drop(stopped);
                    while let Ok(message) = messages.recv() {
                        if matches!(message, Outgoing::Finish) {
                            break;
                        }
                    }
                }
                drop(finished);
            }
        });
    let writer = match writer {
        Ok(writer) => writer,
        Err(_) => {
            shutdown_without_response(&*service);
            return Err(ServiceError::request_failed("无法启动协议输出线程"));
        }
    };

    let mut queues = Vec::new();
    let result = (|| {
        for name in ["devices", "api-models", "model-inventory"] {
            queues.push(request_queue(name, service.clone(), outgoing.clone())?);
        }
        // Stop never waits behind cancellation's history write. The blocked stdin
        // reader must not keep these queues alive on output loss.
        let mut controls = Vec::new();
        for name in ["session-control", "chat-control"] {
            let queue = request_queue(name, service.clone(), outgoing.clone())?;
            controls.push(queue.0.clone());
            queues.push(queue);
        }
        let controls = Arc::new(controls);
        let input = read_lines(input, Arc::downgrade(&controls))?;
        dispatch_lines(
            &input,
            &output_lost,
            &broken,
            &outgoing,
            &*service,
            &queues,
            &mut repeat,
        )
    })();

    // EOF must stop recording before waiting for unrelated inventory or device queries.
    if result != Ok(true) {
        cancel_queries(&*service);
    }
    let writer_deadline = Instant::now() + Duration::from_secs(5);
    if broken.load(Ordering::Acquire)
        && capture_stopped
            .recv_deadline(writer_deadline)
            .is_err_and(|error| error == RecvTimeoutError::Timeout)
    {
        error("Stopping after output loss timed out");
        let _ = outgoing.send(Outgoing::Finish);
        return result.map(|_| ());
    }
    close(&*service);
    let query_deadline = Instant::now() + Duration::from_millis(250);
    for (sender, worker) in queues {
        drop(sender);
        while !worker.is_finished() && Instant::now() < query_deadline {
            thread::sleep(Duration::from_millis(2));
        }
        if worker.is_finished() {
            let _ = worker.join();
        }
    }
    let _ = outgoing.send(Outgoing::Finish);
    if writer_finished.recv_deadline(writer_deadline) == Err(RecvTimeoutError::Timeout) {
        error("Protocol writer did not exit");
    } else {
        let _ = writer.join();
    }
    result.map(|_| ())
}

fn forward_event(
    event: ServiceEvent,
    notify_finished: Option<&Sender<String>>,
    publish: impl FnOnce(Event),
) {
    // Facade producers hold their sequence lock. Enqueue the completion before
    // the writer can expose the event and the client can submit another start.
    if event.name == "finished"
        && let (Some(notify), Some(session_id)) = (notify_finished, &event.session_id)
    {
        let _ = notify.send(session_id.clone());
    }
    publish(event.into());
}

fn close(service: &dyn ServiceFacade) {
    if !matches!(
        catch_unwind(AssertUnwindSafe(|| service.close())),
        Ok(Ok(()))
    ) {
        error("Closing service failed");
    }
}

fn cancel_queries(service: &dyn ServiceFacade) {
    if catch_unwind(AssertUnwindSafe(|| service.cancel_api_queries())).is_err() {
        error("Cancelling API queries failed");
    }
}

fn shutdown_without_response(service: &dyn ServiceFacade) {
    cancel_queries(service);
    close(service);
}

type RequestQueue = (Sender<Request>, JoinHandle<()>);

fn request_queue(
    name: &str,
    service: Arc<dyn ServiceFacade>,
    outgoing: Sender<Outgoing>,
) -> Result<RequestQueue> {
    let (send, pending) = if name.ends_with("-control") {
        bounded(32)
    } else {
        unbounded()
    };
    let thread = thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            if catch_unwind(AssertUnwindSafe(|| {
                for request in pending {
                    respond(request, &*service, &outgoing);
                }
            }))
            .is_err()
            {
                error("Protocol request worker failed");
            }
        })
        .map_err(|_| ServiceError::request_failed("无法启动协议查询线程"))?;
    Ok((send, thread))
}

type Incoming = io::Result<Option<Request>>;

fn read_lines(
    mut input: impl BufRead + Send + 'static,
    controls: std::sync::Weak<Vec<Sender<Request>>>,
) -> Result<Receiver<Incoming>> {
    // A bounded lookahead lets controls pass a busy dispatcher without allowing
    // arbitrary read-ahead. Legacy untargeted commands retain FIFO ordering.
    let (sender, receiver) = bounded(32);
    thread::Builder::new()
        .name("protocol-reader".into())
        .spawn(move || {
            let read = catch_unwind(AssertUnwindSafe(|| {
                loop {
                    let mut line = Vec::new();
                    match input.read_until(b'\n', &mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            let Ok(request) = Request::parse(&line) else {
                                if sender.send(Ok(None)).is_err() {
                                    break;
                                }
                                continue;
                            };
                            let index = match request.method.as_str() {
                                "session.stop" if request.params.contains_key("session_id") => {
                                    Some(0)
                                }
                                "chat.cancel" if request.params.contains_key("meeting_id") => {
                                    Some(1)
                                }
                                _ => None,
                            };
                            if let Some(index) = index {
                                let Some(queues) = controls.upgrade() else {
                                    break;
                                };
                                if queues[index].send(request).is_err() {
                                    let _ = sender
                                        .send(Err(io::Error::other("control worker stopped")));
                                    break;
                                }
                                continue;
                            }
                            let shutdown = request.method == "shutdown";
                            if sender.send(Ok(Some(request))).is_err() || shutdown {
                                break;
                            }
                        }
                        Err(error) => {
                            let _ = sender.send(Err(error));
                            break;
                        }
                    }
                }
            }));
            if read.is_err() {
                let _ = sender.send(Err(io::Error::other("protocol reader panicked")));
            }
        })
        .map_err(|_| ServiceError::request_failed("无法启动协议输入线程"))?;
    Ok(receiver)
}

struct RepeatMeetings {
    remaining: Option<u64>,
    finished: Receiver<String>,
    pending: Option<String>,
}

impl RepeatMeetings {
    fn complete(&mut self, session_id: String) {
        if self.pending.as_ref() == Some(&session_id) {
            self.pending = None;
        }
    }

    fn start(
        &mut self,
        request: Request,
        service: &dyn ServiceFacade,
        outgoing: &Sender<Outgoing>,
    ) {
        // A completion can arrive after select_biased! first checks that
        // channel but before it receives input. Check again before rejecting.
        while let Ok(session_id) = self.finished.try_recv() {
            self.complete(session_id);
        }
        let remaining = self
            .remaining
            .as_mut()
            .expect("verification repeat enabled");
        let response = if self.pending.is_some() || *remaining == 0 {
            let message = if self.pending.is_some() {
                "请等待当前回放会议结束"
            } else {
                "已达到验证会议场数"
            };
            Response {
                id: request.id,
                outcome: Err(WireError::from_service(
                    ServiceError::request_failed(message),
                    |message| service.redact(message),
                )),
            }
        } else {
            let (response, _) = make_response(request, service);
            if let Ok(result) = &response.outcome
                && let Some(session_id) = result["session_id"].as_str()
            {
                *remaining -= 1;
                self.pending = Some(session_id.to_owned());
            }
            response
        };
        let _ = outgoing.send(Outgoing::Response(response));
    }
}

// True means shutdown already attempted the cancellation and close calls.
fn dispatch_lines(
    input: &Receiver<Incoming>,
    output_lost: &Receiver<()>,
    broken: &AtomicBool,
    outgoing: &Sender<Outgoing>,
    service: &dyn ServiceFacade,
    queues: &[RequestQueue],
    repeat: &mut RepeatMeetings,
) -> Result<bool> {
    loop {
        let line = select_biased! {
            recv(output_lost) -> _ => return Ok(false),
            recv(repeat.finished) -> session_id => {
                if broken.load(Ordering::Acquire) {
                    return Ok(false);
                }
                if let Ok(session_id) = session_id {
                    repeat.complete(session_id);
                }
                continue;
            },
            recv(input) -> line => match line {
                Ok(Ok(line)) => line,
                Ok(Err(_)) => return Err(ServiceError::request_failed("读取协议输入失败")),
                Err(_) => return Ok(false),
            },
        };
        if broken.load(Ordering::Acquire) {
            return Ok(false);
        }
        let Some(request) = line else {
            let _ = outgoing.send(Outgoing::Response(Response::invalid_request()));
            continue;
        };
        if repeat.remaining.is_some()
            && request.method == "session.start"
            && request
                .params
                .get("mode")
                .is_none_or(|value| value == "meeting")
        {
            repeat.start(request, service, outgoing);
            continue;
        }
        let queue = match request.method.as_str() {
            "devices.list" => Some(0),
            "profiles.models" | "profiles.agent_version" | "profiles.agent_catalog" => Some(1),
            "models.list" => Some(2),
            _ => None,
        };
        if let Some(index) = queue {
            if let Err(error) = queues[index].0.send(request) {
                let response = Response {
                    id: error.0.id,
                    outcome: Err(WireError::from_service(
                        ServiceError::request_failed("协议查询线程已停止"),
                        str::to_owned,
                    )),
                };
                let _ = outgoing.send(Outgoing::Response(response));
            }
        } else {
            let shutdown = request.method == "shutdown";
            let completed = respond(request, service, outgoing);
            if shutdown {
                return Ok(completed);
            }
        }
    }
}

fn respond(request: Request, service: &dyn ServiceFacade, outgoing: &Sender<Outgoing>) -> bool {
    let (response, completed) = make_response(request, service);
    let _ = outgoing.send(Outgoing::Response(response));
    completed
}

fn make_response(request: Request, service: &dyn ServiceFacade) -> (Response, bool) {
    let Request { id, method, params } = request;
    let drafts: Vec<&str> = match method.as_str() {
        "profiles.models" => params
            .get("api_key")
            .and_then(Value::as_str)
            .into_iter()
            .collect(),
        "profiles.save" => params
            .get("profiles")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|profile| profile["api_key"].as_str())
            .collect(),
        _ => Vec::new(),
    };
    let result = catch_unwind(AssertUnwindSafe(|| {
        let result = Router::new(service)
            .dispatch(&method, &params)
            .and_then(|value| {
                if method == "profiles.models"
                    && let Some(models) = value.as_array()
                    && models
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|id| redact(id, service, &drafts) != id)
                {
                    return Err(ServiceError::request_failed("API 返回了无效的模型 ID。"));
                }
                Ok(value)
            });
        match result {
            Ok(mut value) => {
                redact_result(&method, &mut value, service);
                Ok(value)
            }
            Err(error) => Err(WireError::from_service(error, |message| {
                redact(message, service, &drafts)
            })),
        }
    }));
    let completed = result.is_ok();
    let outcome = result.unwrap_or_else(|_| {
        error("Protocol request panicked");
        Err(WireError::from_service(
            ServiceError::request_failed("请求处理失败"),
            str::to_owned,
        ))
    });
    (Response { id, outcome }, completed)
}

fn redact(message: &str, service: &dyn ServiceFacade, drafts: &[&str]) -> String {
    let without_configured = service.redact(message);
    let remove_drafts = |message: &str| {
        drafts
            .iter()
            .filter(|key| !key.is_empty())
            .fold(message.to_owned(), |text, key| {
                text.replace(key, "[redacted]")
            })
    };
    let without_drafts = remove_drafts(message);
    if without_drafts == message {
        return without_configured;
    }
    let configured_first = remove_drafts(&without_configured);
    if configured_first == service.redact(&without_drafts) {
        configured_first
    } else {
        // A draft and a configured key can overlap in the same field.
        "[redacted]".into()
    }
}

fn redact_text(value: Option<&mut Value>, service: &dyn ServiceFacade) {
    if let Some(Value::String(text)) = value
        && !text.is_empty()
    {
        *text = service.redact(text);
    }
}

fn redact_meeting(meeting: &mut Value, service: &dyn ServiceFacade) {
    redact_text(meeting.get_mut("export_error"), service);
    if let Some(Value::Array(errors)) = meeting.get_mut("summary_errors") {
        for error in errors {
            redact_text(error.get_mut("message"), service);
        }
    }
}

fn redact_translation_status(value: Option<&mut Value>, service: &dyn ServiceFacade) {
    if let Some(value) = value
        && !matches!(
            value.as_str(),
            Some("请为字幕翻译选择 HTTP API 配置" | "请在 API 配置中设置翻译模型和密钥")
        )
    {
        redact_text(Some(value), service);
    }
}

fn redact_snapshot(snapshot: &mut Value, service: &dyn ServiceFacade) {
    redact_text(snapshot.get_mut("summary_state"), service);
    redact_translation_status(snapshot.get_mut("translation_state"), service);
    if let Some(meeting) = snapshot.get_mut("meeting") {
        redact_meeting(meeting, service);
    }
    if let Some(Value::Array(translations)) = snapshot.get_mut("translations") {
        for translation in translations {
            redact_text(translation.get_mut("error"), service);
        }
    }
}

fn redact_chat(chat: &mut Value, service: &dyn ServiceFacade) {
    if let Some(Value::Array(messages)) = chat.get_mut("messages") {
        for message in messages {
            redact_text(message.get_mut("error"), service);
        }
    }
    if let Some(context) = chat.get_mut("context") {
        redact_text(context.get_mut("error"), service);
    }
}

fn redact_result(method: &str, result: &mut Value, service: &dyn ServiceFacade) {
    match method {
        "hello" => {
            if let Some(snapshot) = result.get_mut("snapshot") {
                redact_snapshot(snapshot, service);
            }
        }
        "snapshot" => redact_snapshot(result, service),
        "chat.list" => redact_chat(result, service),
        "chat.context.reset" => redact_text(result.get_mut("error"), service),
        "profiles.agent_catalog" => redact_text(result.get_mut("warning"), service),
        "meetings.open" => redact_meeting(result, service),
        "meetings.export" => redact_text(result.get_mut("error"), service),
        "models.list" | "models.configure" => {
            if let Some(download) = result.get_mut("download") {
                redact_text(download.get_mut("message"), service);
            }
        }
        "models.download" => redact_text(result.get_mut("message"), service),
        _ => {}
    }
}

fn redact_event(event: &mut Event, service: &dyn ServiceFacade) {
    match event.name.as_str() {
        "error" | "summary.error" | "summary.export" => {
            redact_text(Some(&mut event.payload), service)
        }
        "capture.warning" => redact_text(Some(&mut event.payload), service),
        "translation.status" => redact_translation_status(Some(&mut event.payload), service),
        "session.source" | "translation" => redact_text(event.payload.get_mut("error"), service),
        "meeting.loaded" | "meeting.resegmented" => redact_meeting(&mut event.payload, service),
        "chat.updated" => redact_chat(&mut event.payload, service),
        "models.download" => redact_text(event.payload.get_mut("message"), service),
        _ => {}
    }
}

fn write_lines(
    mut output: impl Write,
    messages: &Receiver<Outgoing>,
    service: &dyn ServiceFacade,
) -> io::Result<()> {
    while let Ok(message) = messages.recv() {
        let line = match message {
            Outgoing::Response(response) => response.encode_line()?,
            Outgoing::Event(mut event) => {
                redact_event(&mut event, service);
                event.encode_line()?
            }
            Outgoing::Finish => break,
        };
        output.write_all(line.as_bytes())?;
        output.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod redaction_tests {
    use serde_json::json;

    use super::*;

    const FAKE_KEY: &str = "sk-test-fake-01";

    struct RedactingService;

    impl ServiceFacade for RedactingService {
        fn redact(&self, message: &str) -> String {
            message.replace(FAKE_KEY, "[redacted]")
        }
    }

    #[test]
    fn context_reset_redacts_top_level_error() {
        let mut result = json!({"error": format!("任务失败 {FAKE_KEY}"), "revision": 2});
        redact_result("chat.context.reset", &mut result, &RedactingService);
        assert_eq!(
            result,
            json!({"error": "任务失败 [redacted]", "revision": 2})
        );
    }

    #[test]
    fn agent_catalog_redacts_warning() {
        let mut result = json!({"warning": format!("配置错误 {FAKE_KEY}"), "models": []});
        redact_result("profiles.agent_catalog", &mut result, &RedactingService);
        assert_eq!(
            result,
            json!({"warning": "配置错误 [redacted]", "models": []})
        );
    }
}

#[cfg(test)]
mod repeat_tests {
    use lc_service::{StartSession, StartedSession};
    use serde_json::json;

    use super::*;

    struct Replay;

    impl ServiceFacade for Replay {
        fn redact(&self, message: &str) -> String {
            message.to_owned()
        }

        fn start(&self, request: StartSession) -> Result<StartedSession> {
            Ok(StartedSession {
                session_id: request.title,
            })
        }
    }

    #[test]
    fn next_start_is_accepted_as_soon_as_finished_is_written() {
        let (notify, finished) = unbounded();
        let mut repeat = RepeatMeetings {
            remaining: Some(2),
            finished,
            pending: None,
        };
        let (outgoing, messages) = unbounded();
        let first =
            Request::parse(br#"{"id":1,"method":"session.start","params":{"title":"first"}}"#)
                .unwrap();
        repeat.start(first, &Replay, &outgoing);
        assert_eq!(repeat.pending.as_deref(), Some("first"));

        let finished_event = ServiceEvent {
            sequence: 1,
            session_id: Some("first".into()),
            name: "finished".into(),
            payload: Value::Null,
        };
        forward_event(finished_event, Some(&notify), |event| {
            // Consume the writer's output and handle the next input synchronously
            // before the observer resumes, regardless of thread scheduling.
            outgoing.send(Outgoing::Event(event)).unwrap();
            outgoing.send(Outgoing::Finish).unwrap();
            let mut stdout = Vec::new();
            write_lines(&mut stdout, &messages, &Replay).unwrap();
            let line = stdout.split(|&byte| byte == b'\n').nth(1).unwrap();
            let event: Value = serde_json::from_slice(line).unwrap();
            assert_eq!(event["name"], "finished");
            assert_eq!(event["session_id"], "first");

            let next =
                Request::parse(br#"{"id":2,"method":"session.start","params":{"title":"second"}}"#)
                    .unwrap();
            // Exercise the gate even when input was selected before the
            // dispatcher consumed the completion from its other channel.
            repeat.start(next, &Replay, &outgoing);
            outgoing.send(Outgoing::Finish).unwrap();
            stdout.clear();
            write_lines(&mut stdout, &messages, &Replay).unwrap();
            let response: Value = serde_json::from_slice(&stdout).unwrap();
            assert_eq!(
                response,
                json!({"type": "response", "id": 2, "result": {"session_id": "second"}})
            );
        });
    }
}
