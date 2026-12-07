//! Embedded CPython worker -> native Rust event channel (no subprocess/log parsing).
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};

#[derive(Debug)]
enum Message {
    Event(serde_json::Value),
    Finished(Result<(), String>),
}

#[pyclass]
struct EventSink {
    tx: Sender<Message>,
}

#[pymethods]
impl EventSink {
    fn __call__(&self, event: &Bound<'_, PyAny>) -> PyResult<()> {
        // Serialize a Python dict at the FFI boundary; never parse Workbench logs.
        let json: String = event
            .py()
            .import("json")?
            .call_method1("dumps", (event,))?
            .extract()?;
        let value = serde_json::from_str(&json)
            .map_err(|_| PyRuntimeError::new_err("Invalid event JSON"))?;
        self.tx
            .send(Message::Event(value))
            .map_err(|_| PyRuntimeError::new_err("Rust event receiver closed"))
    }
}

fn execute(
    module_dir: PathBuf,
    job: Option<(PathBuf, PathBuf)>,
    tx: Sender<Message>,
) -> PyResult<()> {
    Python::attach(|py| {
        py.import("sys")?
            .getattr("path")?
            .call_method1("insert", (0, module_dir.to_string_lossy().as_ref()))?;
        let sink = Py::new(py, EventSink { tx })?;
        let module = py.import("bridge_entry")?;
        match job {
            Some((root, config)) => {
                module.getattr("run")?.call1((
                    root.to_string_lossy().as_ref(),
                    config.to_string_lossy().as_ref(),
                    sink,
                ))?;
            }
            None => {
                module.getattr("demo")?.call1((sink,))?;
            }
        }
        Ok(())
    })
}

fn bridge(
    module_dir: PathBuf,
    job: Option<(PathBuf, PathBuf)>,
    mut consume: impl FnMut(serde_json::Value),
) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        // Do not expose raw Python exceptions, which can include sensitive config.
        let result = execute(module_dir, job, tx.clone()).map_err(|err| {
            format!(
                "Python job failed ({})",
                Python::attach(|py| err
                    .get_type(py)
                    .name()
                    .map(|s| s.to_string())
                    .unwrap_or_default())
            )
        });
        let _ = tx.send(Message::Finished(result));
    });
    let result = loop {
        match rx.recv() {
            Ok(Message::Event(event)) => consume(event),
            Ok(Message::Finished(result)) => break result,
            Err(_) => break Err("Python worker stopped without completion".into()),
        }
    };
    worker
        .join()
        .map_err(|_| "Python worker panicked".to_owned())?;
    result
}

fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let module_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let job = match args.as_slice() {
        [demo] if demo == "--demo" => None,
        [root, config] => Some((PathBuf::from(root), PathBuf::from(config))),
        _ => {
            return Err(
                "Usage: organise-python-bridge-spike --demo | WORKBENCH_ROOT DEV_CONFIG".into(),
            )
        }
    };
    bridge(module_dir, job, |event| println!("{event}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_python_events_arrive_in_order_on_rust_thread() {
        let mut events = Vec::new();
        bridge(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .into(),
            None,
            |event| events.push(event),
        )
        .unwrap();
        assert_eq!(events[0]["kind"], "record_started");
        assert_eq!(events[1]["nid"], 123);
        assert_eq!(events[2]["kind"], "pause");
        assert_eq!(events[3]["kind"], "media_failed");
        assert_eq!(events[4]["kind"], "job_finished");
    }
}
