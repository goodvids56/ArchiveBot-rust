//! The `archivebot_wpull` Python module.
//!
//! Built against PyO3 0.15 with the stable ABI of Python 3.6, the newest
//! Python that wpull 1.1 runs on (it and trollius use `async` as a name,
//! which Python 3.7 made a keyword).  The module also loads in later
//! Pythons.
//!
//! In PyO3 0.15, `Option` arguments are optional and default to `None`; the
//! shims pass every argument positionally anyway.

use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::PyBytes;

use crate::{Action, Outcome, RecordInfo};

fn err(e: anyhow::Error) -> PyErr {
    PyRuntimeError::new_err(format!("{e:#}"))
}

fn record(level: Option<i64>, url: Option<String>, top_url: Option<String>) -> RecordInfo {
    RecordInfo {
        level,
        url,
        top_url,
    }
}

/// Hooks for one job; see `wpull_hooks.py`.
#[pyclass(name = "Hooks")]
struct PyHooks(crate::Hooks);

type ActionResult = (&'static str, Vec<String>, Option<i64>);

fn action(o: Outcome<Action>) -> ActionResult {
    (o.value.name(), o.messages, o.concurrency)
}

#[pymethods]
impl PyHooks {
    #[new]
    fn new(py: Python<'_>, redis_url: String, ident: String, log_key: String) -> PyResult<Self> {
        py.allow_threads(|| crate::Hooks::new(&redis_url, &ident, &log_key))
            .map(PyHooks)
            .map_err(err)
    }

    #[staticmethod]
    fn from_env(py: Python<'_>) -> PyResult<Self> {
        py.allow_threads(crate::Hooks::from_env)
            .map(PyHooks)
            .map_err(err)
    }

    /// Returns (accept, messages).
    fn accept_url(
        &self,
        py: Python<'_>,
        url: String,
        level: Option<i64>,
        record_url: Option<String>,
        top_url: Option<String>,
        verdict: bool,
    ) -> (bool, Vec<String>) {
        let o = py.allow_threads(|| {
            self.0
                .accept_url(&url, &record(level, record_url, top_url), verdict)
        });
        (o.value, o.messages)
    }

    fn queued_url(&self) {
        self.0.queued_url();
    }

    fn dequeued_url(&self) {
        self.0.dequeued_url();
    }

    /// Returns (action name, messages, new concurrency or None).
    #[allow(clippy::too_many_arguments)]
    fn handle_result(
        &self,
        py: Python<'_>,
        url: String,
        level: Option<i64>,
        record_url: Option<String>,
        top_url: Option<String>,
        statcode: i64,
        error: Option<String>,
        content_size: Option<i64>,
    ) -> ActionResult {
        action(py.allow_threads(|| {
            self.0.handle_result(
                &url,
                &record(level, record_url, top_url),
                statcode,
                error.as_deref(),
                content_size,
            )
        }))
    }

    /// Returns (action name, messages, None).
    fn handle_pre_response(
        &self,
        py: Python<'_>,
        url: String,
        version: Option<String>,
        fields: Vec<(String, String)>,
    ) -> ActionResult {
        action(py.allow_threads(|| {
            self.0
                .handle_pre_response(&url, version.as_deref(), &fields)
        }))
    }

    fn wait_time(&self) -> f64 {
        self.0.wait_time()
    }

    fn finish_statistics(&self, bytes_downloaded: i64) -> String {
        self.0.finish_statistics(bytes_downloaded)
    }

    fn exit_status(&self, exit_code: i64) -> i64 {
        self.0.exit_status(exit_code)
    }

    fn settings_report(&self) -> String {
        self.0.settings().inspect()
    }
}

/// Duplicate page detection; see `wpull_plugin.py`.
#[pyclass(name = "DupeSpotter")]
struct PyDupeSpotter(crate::DupeSpotter);

#[pymethods]
impl PyDupeSpotter {
    #[new]
    fn new(dupes_db: Option<String>) -> PyResult<Self> {
        crate::DupeSpotter::open(dupes_db.as_deref())
            .map(PyDupeSpotter)
            .map_err(err)
    }

    /// Returns the URL this page duplicates, or None (recording the page).
    fn check(&self, py: Python<'_>, body: &[u8], url: String, is_html: bool) -> Option<String> {
        let body = body.to_vec();
        py.allow_threads(|| self.0.check(&body, &url, is_html))
    }
}

/// `process_body(body, url)`: the page as dupespotter compares it.
#[pyfunction]
fn process_body(py: Python<'_>, body: &[u8], url: String) -> PyObject {
    let body = body.to_vec();
    let processed = py.allow_threads(|| dupespotter::process_body(&body, &url));
    PyBytes::new(py, &processed).into()
}

#[pymodule]
fn archivebot_wpull(_py: Python<'_>, m: &PyModule) -> PyResult<()> {
    m.add_class::<PyHooks>()?;
    m.add_class::<PyDupeSpotter>()?;
    m.add_function(wrap_pyfunction!(process_body, m)?)?;
    Ok(())
}
