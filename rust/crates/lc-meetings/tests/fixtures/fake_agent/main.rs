//! Standalone test agent for both JSONL protocols and Windows lifecycle probes.
use std::io::{self, BufRead, Read, Write};
use std::process::{self, Command, ExitCode};
use std::time::Duration;
use std::{env, thread};

use lc_meetings::agent_process::MAX_LINE_BYTES;
use serde_json::{Value, json};

fn main() -> ExitCode {
    // A probe failure should return a status without a dialog or a stack trace.
    match std::panic::catch_unwind(run) {
        Ok(Ok(code)) => ExitCode::from(code),
        Ok(Err(_)) | Err(_) => ExitCode::from(2),
    }
}

fn run() -> io::Result<u8> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let command = args.first().map_or("", String::as_str);
    // Backend tests launch the normal CLI commands. An isolated test can select a
    // lifecycle probe through its inherited environment without changing those arguments.
    let selected = if matches!(
        command,
        "--version" | "app-server" | "--input-format" | "--print" | "models"
    ) {
        env::var("LC_FAKE_AGENT_MODE")
            .ok()
            .filter(|mode| mode.starts_with("--fixture-"))
    } else {
        None
    };
    let mode = selected.as_deref().unwrap_or(command);
    match mode {
        "--version" => println!("lc-fake-agent 0.1.0"),
        "app-server" | "--fixture-codex-catalog-failure" => {
            return codex(&args, mode == "--fixture-codex-catalog-failure");
        }
        "--input-format" => return agy(&args),
        "--print" if args == ["--print", "/model", "--output-format", "json"] => {
            print!("\u{feff}");
            event(
                json!({"status": "SUCCESS", "command": {"name": "model", "data": {"id": "my-current"}}}),
            )?;
        }
        "models" => print!("my-current\tCurrent model\r\nanother\tAnother model\r\n"),
        "--fixture-argv" => event(json!(args[1..]))?,
        "--fixture-console" => {
            if !no_console() {
                return Ok(3);
            }
            let child = Command::new(env::current_exe()?)
                .arg("--fixture-no-console")
                .output()?;
            if !child.status.success() || !child.stdout.is_empty() {
                return Ok(4);
            }
            let mut input = Vec::new();
            io::stdin().read_to_end(&mut input)?;
            io::stdout().write_all(&input)?;
            eprint!("diagnostic");
        }
        "--fixture-no-console" => return Ok(if no_console() { 0 } else { 3 }),
        "--fixture-tree" | "--fixture-tree-exit" | "--fixture-child" | "--fixture-leaf" => {
            return tree(mode);
        }
        "--fixture-exact-line" => bytes_line(MAX_LINE_BYTES, true)?,
        "--fixture-oversize" => bytes_line(MAX_LINE_BYTES + 1, false)?,
        "--fixture-stream-errors" => {
            let mut output = io::stdout().lock();
            output.write_all(b"\xff\n[]\n{\"event\":\n")?;
            output.write_all(b"\xef\xbb\xbf{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"body\"}}")?;
        }
        "--fixture-half-line" => print!("{{\"event\":"),
        "--fixture-hang" => {
            println!("first");
            hang();
        }
        "--fixture-flood" => {
            println!("first");
            // Fill the receiver queue and then block on the operating-system pipe.
            let line = "x".repeat(1024);
            for _ in 0..256 {
                writeln!(io::stdout().lock(), "{line}")?;
            }
            hang();
        }
        "--fixture-heartbeat" => {
            for _ in 0..200 {
                println!("heartbeat");
                thread::sleep(Duration::from_millis(20));
            }
        }
        "--fixture-nonzero" => {
            eprint!("private sk-test-fake-01: not logged in");
            return Ok(7);
        }
        "--fixture-crash" => return crash(),
        "--fixture-early-exit" => {}
        "--fixture-stderr" => {
            let mut errors = io::stderr().lock();
            errors.write_all(&[b'a'; 24 * 1024])?;
            errors.write_all(&[b'b'; 32 * 1024 - 4])?;
            errors.write_all(b"tail")?;
        }
        "--fixture-close-input" => {
            // Exit without consuming pending stdin, with a provider diagnostic.
            eprint!("private sk-test-fake-01: usage limit");
            return Ok(8);
        }
        _ => return Ok(2),
    }
    Ok(0)
}

fn event(value: Value) -> io::Result<()> {
    let mut output = io::stdout().lock();
    writeln!(output, "{value}")?;
    output.flush()
}

fn reply(id: &Value, result: Value) -> io::Result<()> {
    event(json!({"id": id, "result": result}))
}

fn meeting_reply() -> io::Result<Option<String>> {
    // A test opts in per executable copy, so parallel tests can supply different replies.
    match std::fs::read_to_string(env::current_exe()?.with_extension("reply.json")) {
        Ok(reply) => Ok(Some(reply)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn codex(args: &[String], fail_catalog: bool) -> io::Result<u8> {
    let mut initialized = false;
    for line in io::stdin().lock().lines() {
        let Some(request) = line
            .ok()
            .and_then(|line| serde_json::from_str::<Value>(&line).ok())
        else {
            return Ok(3);
        };
        let params = &request["params"];
        let id = &request["id"];
        match request["method"].as_str() {
            Some("initialize") => reply(id, json!({}))?,
            Some("initialized") => initialized = true,
            Some("config/read") if initialized => reply(
                id,
                json!({
                    "config": {"model": "configured", "mcp_servers": {"external": {"enabled": true}}}
                }),
            )?,
            Some("model/list") if params["cursor"].is_null() => reply(
                id,
                json!({
                    "data": [{"id": "recommended", "isDefault": true}, {"id": "hidden", "hidden": true}],
                    "nextCursor": "next"
                }),
            )?,
            Some("model/list") if params["cursor"] == "next" && fail_catalog => {
                eprint!("private sk-test-fake-01: not logged in");
                return Ok(7);
            }
            Some("model/list") if params["cursor"] == "next" => reply(
                id,
                json!({
                    "data": [{"id": "configured", "displayName": "Configured model"}]
                }),
            )?,
            Some("thread/start")
                if args.iter().any(|arg| arg == "shell_tool")
                    && params["sandbox"] == "read-only"
                    && params["approvalPolicy"] == "never"
                    && params["ephemeral"] == true
                    && params["config"]["mcp_servers"]["external"]["enabled"] == false =>
            {
                reply(id, json!({"thread": {"id": "t", "ephemeral": true}}))?;
            }
            Some("turn/start")
                if params["threadId"] == "t" && params["input"][0]["type"] == "text" =>
            {
                let response = meeting_reply()?;
                let delta = response.as_deref().unwrap_or("合成");
                let text = response.as_deref().unwrap_or(" 合成结果 ");
                let item = json!({"id": "a", "type": "agentMessage", "phase": "final_answer"});
                event(
                    json!({"method": "item/started", "params": {"threadId": "t", "turnId": "u", "item": item}}),
                )?;
                reply(id, json!({"turn": {"id": "u"}}))?;
                event(json!({"method": "item/agentMessage/delta", "params": {
                    "threadId": "t", "turnId": "u", "itemId": "a", "delta": delta
                }}))?;
                event(json!({"method": "item/completed", "params": {
                    "threadId": "t", "turnId": "u",
                    "item": {"id": "a", "type": "agentMessage", "text": text}
                }}))?;
                event(json!({"method": "turn/completed", "params": {
                    "threadId": "t", "turn": {"id": "u", "status": "completed"}
                }}))?;
            }
            _ => return Ok(4),
        }
    }
    Ok(0)
}

fn agy(args: &[String]) -> io::Result<u8> {
    let settings = args
        .windows(2)
        .find(|pair| pair[0] == "--settings")
        .and_then(|pair| serde_json::from_str::<Value>(&pair[1]).ok());
    if !args.iter().any(|arg| arg == "--disable-slash-commands")
        || !settings.is_some_and(|settings| {
            settings["toolPermission"] == "strict"
                && settings["permissions"]["deny"]
                    .as_array()
                    .is_some_and(|deny| deny.len() == 6)
        })
    {
        return Ok(4);
    }
    let mut message = String::new();
    io::stdin().read_to_string(&mut message)?;
    let valid = serde_json::from_str::<Value>(&message)
        .is_ok_and(|value| value["event"] == "user" && value["message"]["content"].is_string());
    if !valid {
        return Ok(5);
    }
    let response = meeting_reply()?;
    let delta = response.as_deref().unwrap_or("合成");
    let text = response.as_deref().unwrap_or(" 合成结果 ");
    event(
        json!({"event": "step_update", "step_update": {"step_type": "tool", "text_delta": "hidden"}}),
    )?;
    event(
        json!({"event": "step_update", "step_update": {"step_type": "agent_response", "text_delta": delta}}),
    )?;
    event(json!({"event": "result", "result": {"status": "SUCCESS", "response": text}}))?;
    Ok(0)
}

fn bytes_line(mut length: usize, newline: bool) -> io::Result<()> {
    let buffer = [b'x'; 8192];
    let mut output = io::stdout().lock();
    length -= usize::from(newline);
    while length != 0 {
        let amount = length.min(buffer.len());
        output.write_all(&buffer[..amount])?;
        length -= amount;
    }
    if newline {
        output.write_all(b"\n")?;
    }
    output.flush()
}

fn tree(mode: &str) -> io::Result<u8> {
    if !no_console() {
        return Ok(3);
    }
    println!("pid {}", process::id());
    let child = match mode {
        "--fixture-leaf" => hang(),
        "--fixture-child" => "--fixture-leaf",
        _ => "--fixture-child",
    };
    // Deliberately inherit the parent's standard handles and use default creation flags.
    let mut child = Command::new(env::current_exe()?).arg(child).spawn()?;
    if mode == "--fixture-tree-exit" {
        // This case intentionally leaves the child running for the parent job to collect.
        #[allow(clippy::zombie_processes)]
        return Ok(0);
    }
    child.wait()?;
    Ok(0)
}

fn hang() -> ! {
    // Keep the fixture self-limiting even if a process-lifecycle test fails.
    thread::sleep(Duration::from_secs(20));
    process::exit(9)
}

#[cfg(windows)]
fn no_console() -> bool {
    use windows_sys::Win32::System::Console::GetConsoleWindow;
    // SAFETY: Queries the current process and returns a borrowed window handle.
    unsafe { GetConsoleWindow().is_null() }
}

#[cfg(not(windows))]
fn no_console() -> bool {
    true
}

#[cfg(windows)]
fn crash() -> io::Result<u8> {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        GetErrorMode, RaiseException, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX,
        SEM_NOOPENFILEERRORBOX,
    };
    const FLAGS: u32 = SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX;
    // SAFETY: This call only reads this process's inherited error mode.
    if unsafe { GetErrorMode() } & FLAGS != FLAGS {
        return Ok(3);
    }
    // SAFETY: This intentional noncontinuable exception is confined to the standalone test
    // process. It passes zero arguments and no argument buffer.
    unsafe { RaiseException(0xe000_0021, 1, 0, std::ptr::null()) };
    Ok(4)
}

#[cfg(not(windows))]
fn crash() -> io::Result<u8> {
    process::abort()
}
