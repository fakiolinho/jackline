//! Python binding for the Jackline kernel (`jackline._jackline`).
//!
//! Thin by design: it converts values and errors. Every decision is made in
//! `jackline-core`.

use std::sync::{Arc, Mutex};

use jackline_core::{
    canonical::hex, EffectClass, EffectRequest, Entry, Kernel as CoreKernel, KernelError, Outcome, Proposal,
    Replayed,
};
use jackline_journal::SqliteStore;
use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};
use serde_json::{Map, Number, Value};

create_exception!(_jackline, JacklineError, PyException, "Base class for Jackline errors.");
create_exception!(_jackline, Divergence, JacklineError, "A replay doesn't match its recording.");
create_exception!(_jackline, RunExists, JacklineError, "A run with this ID is already in the journal.");
create_exception!(_jackline, RunNotFound, JacklineError, "No run with this ID is in the journal.");
create_exception!(_jackline, JournalTampered, JacklineError, "A journal's hash chain is broken.");

fn to_py_err(e: KernelError) -> PyErr {
    let msg = e.to_string();
    match e {
        KernelError::Divergence(_) => Divergence::new_err(msg),
        KernelError::RunExists(_) => RunExists::new_err(msg),
        KernelError::RunNotFound(_) => RunNotFound::new_err(msg),
        KernelError::ChainBroken { .. } => JournalTampered::new_err(msg),
        _ => JacklineError::new_err(msg),
    }
}

/// Convert a Python value to JSON. Accepts None, bool, int, float, str, and
/// lists, tuples and dicts (with str keys) of those.
fn to_json(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    if obj.is_none() {
        return Ok(Value::Null);
    }
    if let Ok(b) = obj.cast::<PyBool>() {
        return Ok(Value::Bool(b.is_true()));
    }
    if obj.is_instance_of::<PyInt>() {
        if let Ok(i) = obj.extract::<i64>() {
            return Ok(Value::Number(i.into()));
        }
        if let Ok(u) = obj.extract::<u64>() {
            return Ok(Value::Number(u.into()));
        }
        return Err(PyValueError::new_err("integers must fit in 64 bits"));
    }
    if let Ok(f) = obj.cast::<PyFloat>() {
        return Number::from_f64(f.value())
            .map(Value::Number)
            .ok_or_else(|| PyValueError::new_err("NaN and infinity can't be recorded"));
    }
    if let Ok(s) = obj.cast::<PyString>() {
        return Ok(Value::String(s.to_str()?.to_owned()));
    }
    if let Ok(list) = obj.cast::<PyList>() {
        return list.iter().map(|x| to_json(&x)).collect::<PyResult<Vec<_>>>().map(Value::Array);
    }
    if let Ok(tuple) = obj.cast::<PyTuple>() {
        return tuple.iter().map(|x| to_json(&x)).collect::<PyResult<Vec<_>>>().map(Value::Array);
    }
    if let Ok(dict) = obj.cast::<PyDict>() {
        let mut map = Map::new();
        for (k, v) in dict.iter() {
            let key = k
                .cast::<PyString>()
                .map_err(|_| PyTypeError::new_err("dictionary keys must be strings"))?
                .to_str()?
                .to_owned();
            map.insert(key, to_json(&v)?);
        }
        return Ok(Value::Object(map));
    }
    Err(PyTypeError::new_err(format!(
        "can't record a value of type `{}`; use plain data (dict, list, str, int, float, bool, None)",
        obj.get_type().name()?
    )))
}

fn to_py<'py>(py: Python<'py>, value: &Value) -> PyResult<Bound<'py, PyAny>> {
    Ok(match value {
        Value::Null => py.None().into_bound(py),
        Value::Bool(b) => PyBool::new(py, *b).to_owned().into_any(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.into_pyobject(py)?.into_any()
            } else if let Some(u) = n.as_u64() {
                u.into_pyobject(py)?.into_any()
            } else {
                n.as_f64().unwrap_or(f64::NAN).into_pyobject(py)?.into_any()
            }
        }
        Value::String(s) => PyString::new(py, s).into_any(),
        Value::Array(items) => {
            let list = PyList::empty(py);
            for item in items {
                list.append(to_py(py, item)?)?;
            }
            list.into_any()
        }
        Value::Object(map) => {
            let dict = PyDict::new(py);
            for (k, v) in map {
                dict.set_item(k, to_py(py, v)?)?;
            }
            dict.into_any()
        }
    })
}

#[pyclass(frozen, module = "jackline._jackline")]
struct Kernel {
    inner: Mutex<CoreKernel>,
}

impl Kernel {
    fn with<R>(&self, f: impl FnOnce(&mut CoreKernel) -> Result<R, KernelError>) -> PyResult<R> {
        f(&mut self.inner.lock().unwrap()).map_err(to_py_err)
    }
}

#[pymethods]
impl Kernel {
    /// Open (or create) a SQLite journal file.
    #[staticmethod]
    fn open(path: &str) -> PyResult<Self> {
        let store = SqliteStore::open(path).map_err(|e| JacklineError::new_err(e.to_string()))?;
        Ok(Self { inner: Mutex::new(CoreKernel::new(Arc::new(store))) })
    }

    /// An in-memory journal, for tests.
    #[staticmethod]
    fn memory() -> PyResult<Self> {
        let store = SqliteStore::in_memory().map_err(|e| JacklineError::new_err(e.to_string()))?;
        Ok(Self { inner: Mutex::new(CoreKernel::new(Arc::new(store))) })
    }

    #[pyo3(signature = (run_id, input, code_version=None, now_ms=0))]
    fn start_run(
        &self,
        py: Python<'_>,
        run_id: &str,
        input: &Bound<'_, PyAny>,
        code_version: Option<String>,
        now_ms: u64,
    ) -> PyResult<()> {
        let input = to_json(input)?;
        py.detach(|| self.with(|k| k.start_run(run_id, input, code_version, now_ms)))
    }

    /// Open a recorded run for replay under `replay_key`. Returns its recorded input.
    fn open_replay<'py>(&self, py: Python<'py>, run_id: &str, replay_key: &str) -> PyResult<Bound<'py, PyAny>> {
        let input = py.detach(|| self.with(|k| k.open_replay(run_id, replay_key)))?;
        to_py(py, &input)
    }

    #[pyo3(signature = (run_id, task_path, effect_kind, target, args, effect_class="irreversible", mocked=false))]
    #[allow(clippy::too_many_arguments)]
    fn propose<'py>(
        &self,
        py: Python<'py>,
        run_id: &str,
        task_path: &str,
        effect_kind: &str,
        target: &str,
        args: &Bound<'_, PyAny>,
        effect_class: &str,
        mocked: bool,
    ) -> PyResult<Bound<'py, PyDict>> {
        let effect_class = EffectClass::parse(effect_class)
            .ok_or_else(|| PyValueError::new_err("effect_class must be read_only, idempotent or irreversible"))?;
        let req = EffectRequest {
            task_path: task_path.into(),
            effect_kind: effect_kind.into(),
            target: target.into(),
            args: to_json(args)?,
            effect_class,
            mocked,
        };
        let proposal = py.detach(|| self.with(|k| k.propose(run_id, req)))?;
        let out = PyDict::new(py);
        match proposal {
            Proposal::Allowed { effect_id, identity, idempotency_key } => {
                out.set_item("status", "allowed")?;
                out.set_item("effect_id", effect_id)?;
                out.set_item("identity", identity.to_string())?;
                out.set_item("idempotency_key", idempotency_key)?;
            }
            Proposal::Replayed { identity, result } => {
                out.set_item("identity", identity.to_string())?;
                match result {
                    Replayed::Ok { value_id } => {
                        out.set_item("status", "replayed")?;
                        out.set_item("value_id", value_id)?;
                    }
                    Replayed::Error { error_type, message } => {
                        out.set_item("status", "replayed_error")?;
                        out.set_item("error_type", error_type)?;
                        out.set_item("message", message)?;
                    }
                }
            }
        }
        Ok(out)
    }

    /// Record a successful outcome. Returns the value's ID.
    fn complete_ok(&self, py: Python<'_>, run_id: &str, effect_id: u64, value: &Bound<'_, PyAny>) -> PyResult<u64> {
        let value = to_json(value)?;
        let id = py.detach(|| self.with(|k| k.complete(run_id, effect_id, Outcome::Ok { value })))?;
        Ok(id.expect("ok outcomes always store a value"))
    }

    /// Record a failed outcome.
    fn complete_error(&self, py: Python<'_>, run_id: &str, effect_id: u64, error_type: &str, message: &str) -> PyResult<()> {
        let outcome = Outcome::Error { error_type: error_type.into(), message: message.into() };
        py.detach(|| self.with(|k| k.complete(run_id, effect_id, outcome)))?;
        Ok(())
    }

    fn reveal<'py>(&self, py: Python<'py>, run_id: &str, value_id: u64) -> PyResult<Bound<'py, PyAny>> {
        let value = self.with(|k| k.reveal(run_id, value_id))?;
        to_py(py, &value)
    }

    #[pyo3(signature = (run_id, status, output=None, error=None))]
    fn end_run(
        &self,
        py: Python<'_>,
        run_id: &str,
        status: &str,
        output: Option<&Bound<'_, PyAny>>,
        error: Option<String>,
    ) -> PyResult<()> {
        let output = output.map(to_json).transpose()?;
        py.detach(|| self.with(|k| k.end_run(run_id, status, output, error)))
    }

    fn close(&self, run_id: &str) {
        self.inner.lock().unwrap().close(run_id);
    }

    /// A run's journal entries as dicts, after checking the hash chain.
    fn entries<'py>(&self, py: Python<'py>, run_id: &str) -> PyResult<Bound<'py, PyList>> {
        let entries = self.with(|k| k.entries(run_id))?;
        let list = PyList::empty(py);
        for e in entries {
            let body = serde_json::to_value(&e.entry).map_err(|err| JacklineError::new_err(err.to_string()))?;
            let d = to_py(py, &body)?;
            let d = d.cast::<PyDict>()?;
            d.set_item("seq", e.seq)?;
            d.set_item("hash", hex(&e.hash))?;
            list.append(d)?;
        }
        Ok(list)
    }

    fn list_runs(&self) -> PyResult<Vec<String>> {
        self.with(|k| k.list_runs())
    }
}

/// Which journal entry kinds exist (for documentation and tests).
#[pyfunction]
fn entry_kinds() -> Vec<&'static str> {
    // Kept in sync with jackline_core::Entry by the match below.
    fn _exhaustive(e: &Entry) {
        match e {
            Entry::RunStarted { .. } | Entry::Intent { .. } | Entry::Result { .. } | Entry::RunEnded { .. } => {}
        }
    }
    vec!["run_started", "intent", "result", "run_ended"]
}

#[pymodule]
fn _jackline(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add_class::<Kernel>()?;
    m.add_function(wrap_pyfunction!(entry_kinds, m)?)?;
    m.add("JacklineError", py.get_type::<JacklineError>())?;
    m.add("Divergence", py.get_type::<Divergence>())?;
    m.add("RunExists", py.get_type::<RunExists>())?;
    m.add("RunNotFound", py.get_type::<RunNotFound>())?;
    m.add("JournalTampered", py.get_type::<JournalTampered>())?;
    m.add("__version__", jackline_core::kernel::JACKLINE_VERSION)?;
    Ok(())
}
