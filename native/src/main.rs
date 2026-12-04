mod engine;
mod kernel;
mod kernelspec;
mod notebook;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

enum Input {
    Line(String),
    Wake { urgent: bool },
    Closed,
}

fn emit(value: &Value) -> Result<()> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    serde_json::to_writer(&mut out, value)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let argument = |name: &str| {
        args.windows(2)
            .find(|pair| pair[0] == name)
            .map(|pair| pair[1].clone())
    };
    let python = argument("--python").unwrap_or_else(|| "python3".into());
    let converter = PathBuf::from(argument("--converter").context("--converter is required")?);
    let mut backend = engine::Engine::new(python, &converter)?;
    let (send, receive) = mpsc::channel();
    let pending = Arc::new(AtomicBool::new(false));
    let pending_urgent = Arc::new(AtomicBool::new(false));
    {
        let send = send.clone();
        let pending = pending.clone();
        let pending_urgent = pending_urgent.clone();
        // One queued wake covers every event a worker adds before the next poll.
        kernel::set_wake(move |urgent| {
            let flag = if urgent { &pending_urgent } else { &pending };
            if !flag.swap(true, Ordering::SeqCst) {
                let _ = send.send(Input::Wake { urgent });
            }
        });
    }
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else {
                break;
            };
            if !line.trim().is_empty() && send.send(Input::Line(line)).is_err() {
                return;
            }
        }
        let _ = send.send(Input::Closed);
    });
    // Running cells poll on a fixed tick, which batches their output. Replies,
    // status changes and input requests are read at once. Otherwise the loop
    // sleeps until a request arrives or a kernel queues an event.
    const TICK: Duration = Duration::from_millis(10);
    let mut last_poll = Instant::now();
    loop {
        let busy = backend.is_busy();
        let input = if busy {
            receive
                .recv_timeout((last_poll + TICK).saturating_duration_since(Instant::now()))
                .ok()
        } else if backend.has_kernels() {
            receive.recv_timeout(Duration::from_secs(1)).ok()
        } else {
            receive.recv().ok()
        };
        pending.store(false, Ordering::SeqCst);
        pending_urgent.store(false, Ordering::SeqCst);
        match input {
            Some(Input::Line(line)) => {
                let request: Value = match serde_json::from_str(&line) {
                    Ok(value) => value,
                    Err(error) => {
                        emit(&json!({"id":null,"error":format!("Invalid request: {error}")}))?;
                        continue;
                    }
                };
                let id = &request["id"];
                let Some(method) = request["method"].as_str() else {
                    emit(&json!({"id":id,"error":"Missing method"}))?;
                    continue;
                };
                if method == "shutdown" {
                    emit(&json!({"id":id,"result":null}))?;
                    break;
                }
                let result = backend.dispatch(method, &request["params"]);
                // Publish mutations before acknowledging the command so the
                // next editor action sees the new cell positions and outputs.
                match backend.events() {
                    Ok(events) => {
                        for event in events {
                            emit(&event)?;
                        }
                    }
                    Err(error) => emit(&json!({"event":"error","message":format!("{error:#}")}))?,
                }
                match result {
                    Ok(result) => emit(&json!({"id":id,"result":result}))?,
                    Err(error) => {
                        if let Some(comparison) = error.downcast_ref::<engine::SourceComparison>() {
                            emit(&json!({"id":id,"comparison":comparison.0}))?;
                        } else {
                            emit(&json!({"id":id,"error":format!("{error:#}")}))?;
                        }
                    }
                }
                if !backend.is_busy() {
                    release_free_memory();
                }
            }
            Some(Input::Closed) => break,
            Some(Input::Wake { urgent: false }) if busy && last_poll.elapsed() < TICK => continue,
            Some(Input::Wake { .. }) | None => {}
        }
        last_poll = Instant::now();
        if let Err(error) = backend.poll() {
            emit(&json!({"event":"error","message":format!("{error:#}")}))?;
        }
        match backend.events() {
            Ok(events) => {
                for event in events {
                    emit(&event)?;
                }
            }
            Err(error) => emit(&json!({"event":"error","message":format!("{error:#}")}))?,
        }
        if busy && !backend.is_busy() {
            release_free_memory();
        }
    }
    Ok(())
}

/// Returns pages freed by a large request to the system once the reply is sent.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn release_free_memory() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }
    unsafe { malloc_trim(0) };
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn release_free_memory() {}

fn main() {
    if let Err(error) = run() {
        eprintln!("ipynb-engine: {error:#}");
        std::process::exit(1);
    }
}
