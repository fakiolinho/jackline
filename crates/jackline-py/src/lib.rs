//! Python binding for the Jackline kernel (`jackline._jackline`).
//!
//! Thin by design: it converts values and errors. Every decision is made in
//! `jackline-core`.

use std::sync::{Arc, Mutex};

use jackline_core::entry::{
    BudgetConfig, Constraint, CostVector, LabelSpec, Policy, Readers, Refusal,
};
use jackline_core::kernel::{
    AccountStatus, ApprovalDecision, ArgSource, CostRequest, InputRef, Narrowing,
};
use jackline_core::pricing::{PriceBook, Usage};
use jackline_core::CallIdentity;
use jackline_core::{
    canonical::hex, EffectClass, EffectRequest, Kernel as CoreKernel, KernelError, Outcome,
    Proposal, Replayed,
};
use jackline_journal::SqliteStore;
use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};
use std::collections::BTreeMap;

use serde_json::{json, Map, Number, Value};

create_exception!(
    _jackline,
    JacklineError,
    PyException,
    "Base class for Jackline errors."
);
create_exception!(
    _jackline,
    Divergence,
    JacklineError,
    "A replay doesn't match its recording."
);
create_exception!(
    _jackline,
    RunExists,
    JacklineError,
    "A run with this ID is already in the journal."
);
create_exception!(
    _jackline,
    RunNotFound,
    JacklineError,
    "No run with this ID is in the journal."
);
create_exception!(
    _jackline,
    JournalTampered,
    JacklineError,
    "A journal's hash chain is broken."
);
create_exception!(
    _jackline,
    KernelRefused,
    JacklineError,
    "The kernel refused (args: message, refusal dict)."
);
create_exception!(
    _jackline,
    CodeChanged,
    JacklineError,
    "The run was recorded with different code (spec G9)."
);
create_exception!(
    _jackline,
    RunFinished,
    JacklineError,
    "The run already finished and can't be resumed."
);

fn refusal_json(r: &Refusal) -> Value {
    jackline_bindings::refusal_json(r)
}

fn to_py_err(e: KernelError) -> PyErr {
    let msg = e.to_string();
    match e {
        KernelError::Divergence(_) => Divergence::new_err(msg),
        KernelError::RunExists(_) => RunExists::new_err(msg),
        KernelError::RunNotFound(_) => RunNotFound::new_err(msg),
        KernelError::ChainBroken { .. } | KernelError::Tampered(_) => JournalTampered::new_err(msg),
        KernelError::CodeChanged { .. } => CodeChanged::new_err(msg),
        KernelError::RunFinished(..) => RunFinished::new_err(msg),
        KernelError::InvalidExtraction(_) => PyValueError::new_err(msg),
        KernelError::Refused(r) => Python::attach(|py| match to_py(py, &refusal_json(&r)) {
            Ok(d) => KernelRefused::new_err((msg, d.unbind())),
            Err(e) => e,
        }),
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
        return list
            .iter()
            .map(|x| to_json(&x))
            .collect::<PyResult<Vec<_>>>()
            .map(Value::Array);
    }
    if let Ok(tuple) = obj.cast::<PyTuple>() {
        return tuple
            .iter()
            .map(|x| to_json(&x))
            .collect::<PyResult<Vec<_>>>()
            .map(Value::Array);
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

// ---------------------------------------------------------------- dict helpers

fn bind_err(err: jackline_bindings::BindError) -> PyErr {
    match err.kind {
        jackline_bindings::BindErrorKind::Type => PyTypeError::new_err(err.message),
        jackline_bindings::BindErrorKind::Value => PyValueError::new_err(err.message),
    }
}

fn budget_from(obj: Option<&Bound<'_, PyAny>>) -> PyResult<BudgetConfig> {
    let Some(obj) = obj else {
        return Ok(BudgetConfig::default());
    };
    jackline_bindings::budget_from_json(&to_json(obj)?).map_err(bind_err)
}

fn prices_from(obj: Option<&Bound<'_, PyAny>>) -> PyResult<PriceBook> {
    let Some(obj) = obj else {
        return Ok(PriceBook::default());
    };
    jackline_bindings::prices_from_json(&to_json(obj)?).map_err(bind_err)
}

fn cost_from(obj: Option<&Bound<'_, PyAny>>) -> PyResult<CostRequest> {
    let Some(obj) = obj else {
        return Ok(CostRequest::default());
    };
    jackline_bindings::cost_from_json(&to_json(obj)?).map_err(bind_err)
}

fn usage_from(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Option<(Usage, Option<String>)>> {
    let Some(obj) = obj else { return Ok(None) };
    if obj.is_none() {
        return Ok(None);
    }
    jackline_bindings::usage_from_json(&to_json(obj)?).map_err(bind_err)
}

fn from_json<T: serde::de::DeserializeOwned>(v: Value, what: &str) -> PyResult<T> {
    jackline_bindings::from_json(v, what).map_err(bind_err)
}

fn input_ref(v: &Value) -> PyResult<InputRef> {
    jackline_bindings::input_ref(v).map_err(bind_err)
}

fn input_refs(v: &Value) -> PyResult<Vec<InputRef>> {
    jackline_bindings::input_refs(v).map_err(bind_err)
}

fn arg_sources_from(obj: Option<&Bound<'_, PyAny>>) -> PyResult<BTreeMap<String, ArgSource>> {
    let Some(obj) = obj else {
        return Ok(BTreeMap::new());
    };
    jackline_bindings::arg_sources_from_json(&to_json(obj)?).map_err(bind_err)
}

fn cost_json(c: &CostVector) -> Value {
    jackline_bindings::cost_json(c)
}

fn status_json(s: &AccountStatus) -> Value {
    jackline_bindings::status_json(s)
}

/// A kernel proposal as a Python dict, with a `status` key.
fn proposal_dict(py: Python<'_>, proposal: Proposal) -> PyResult<Bound<'_, PyDict>> {
    let out = PyDict::new(py);
    match proposal {
        Proposal::Allowed {
            effect_id,
            identity,
            idempotency_key,
            deadline_ms,
        } => {
            out.set_item("status", "allowed")?;
            out.set_item("effect_id", effect_id)?;
            out.set_item("identity", identity.to_string())?;
            out.set_item("idempotency_key", idempotency_key)?;
            out.set_item("deadline_ms", deadline_ms)?;
        }
        Proposal::Replayed { identity, result } => {
            out.set_item("identity", identity.to_string())?;
            match result {
                Replayed::Ok { value_id } => {
                    out.set_item("status", "replayed")?;
                    out.set_item("value_id", value_id)?;
                }
                Replayed::Error {
                    error_type,
                    message,
                } => {
                    out.set_item("status", "replayed_error")?;
                    out.set_item("error_type", error_type)?;
                    out.set_item("message", message)?;
                }
            }
        }
        Proposal::Refused { identity, refusal } => {
            out.set_item("status", "refused")?;
            out.set_item("identity", identity.to_string())?;
            out.set_item("refusal", to_py(py, &refusal_json(&refusal))?)?;
        }
        Proposal::NeedsApproval(r) => {
            out.set_item("status", "needs_approval")?;
            out.set_item("identity", r.identity.to_string())?;
            let labels = serde_json::to_value(&r.arg_labels).expect("labels serialize");
            let request = json!({
                "approval_id": r.approval_id,
                "target": r.target,
                "args": r.args,
                "arg_labels": labels,
                "call_label": serde_json::to_value(&r.call_label).expect("labels serialize"),
                "summary": r.summary,
                "findings": serde_json::to_value(&r.findings).expect("findings serialize"),
                "digest": r.digest,
                "requested_at_ms": r.requested_at_ms,
                "expires_ms": r.expires_ms,
            });
            out.set_item("request", to_py(py, &request)?)?;
        }
        Proposal::InDoubt(i) => {
            out.set_item("status", "in_doubt")?;
            out.set_item("identity", i.identity.to_string())?;
            out.set_item("target", i.target)?;
            out.set_item("args", to_py(py, &i.args)?)?;
            out.set_item("idempotency_key", i.idempotency_key)?;
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- the kernel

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
        Ok(Self {
            inner: Mutex::new(CoreKernel::new(Arc::new(store))),
        })
    }

    /// An in-memory journal, for tests.
    #[staticmethod]
    fn memory() -> PyResult<Self> {
        let store = SqliteStore::in_memory().map_err(|e| JacklineError::new_err(e.to_string()))?;
        Ok(Self {
            inner: Mutex::new(CoreKernel::new(Arc::new(store))),
        })
    }

    #[pyo3(signature = (run_id, input, code_version=None, now_ms=0, budget=None, prices=None, policy=None, allowed_tools=None, approvals_enabled=false))]
    #[allow(clippy::too_many_arguments)]
    fn start_run(
        &self,
        py: Python<'_>,
        run_id: &str,
        input: &Bound<'_, PyAny>,
        code_version: Option<String>,
        now_ms: u64,
        budget: Option<&Bound<'_, PyAny>>,
        prices: Option<&Bound<'_, PyAny>>,
        policy: Option<&Bound<'_, PyAny>>,
        allowed_tools: Option<Vec<String>>,
        approvals_enabled: bool,
    ) -> PyResult<()> {
        let input = to_json(input)?;
        let budget = budget_from(budget)?;
        let prices = prices_from(prices)?;
        let policy: Policy = match policy {
            Some(p) => from_json(to_json(p)?, "policy")?,
            None => Policy::default(),
        };
        py.detach(|| {
            self.with(|k| {
                k.start_run(
                    run_id,
                    input,
                    code_version,
                    now_ms,
                    budget,
                    prices,
                    policy,
                    allowed_tools,
                    approvals_enabled,
                )
            })
        })
    }

    /// Write a new single-file journal holding a verified prefix of `run_id`
    /// through `until` (default: the whole run). Returns the number of entries.
    #[pyo3(signature = (run_id, target, until=None))]
    fn snapshot(
        &self,
        py: Python<'_>,
        run_id: &str,
        target: &str,
        until: Option<&str>,
    ) -> PyResult<usize> {
        let entries = py.detach(|| self.with(|k| k.snapshot_entries(run_id, until)))?;
        SqliteStore::write_snapshot(target, &entries)
            .map_err(|e| JacklineError::new_err(e.to_string()))?;
        Ok(entries.len())
    }

    /// Open a recorded run for replay under `replay_key`. Returns its recorded input.
    fn open_replay<'py>(
        &self,
        py: Python<'py>,
        run_id: &str,
        replay_key: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        let input = py.detach(|| self.with(|k| k.open_replay(run_id, replay_key)))?;
        to_py(py, &input)
    }

    #[pyo3(signature = (
        run_id, task_path, effect_kind, target, args,
        effect_class="irreversible", mocked=false, account=0, cost=None, inputs=None, now_ms=0,
        capability=None, arg_sources=None, output_label=None, manifest_digest=None, host_approval=false,
        proposed_by=None, extraction_schema=None
    ))]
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
        account: u32,
        cost: Option<&Bound<'_, PyAny>>,
        inputs: Option<&Bound<'_, PyAny>>,
        now_ms: u64,
        capability: Option<u32>,
        arg_sources: Option<&Bound<'_, PyAny>>,
        output_label: Option<&Bound<'_, PyAny>>,
        manifest_digest: Option<String>,
        host_approval: bool,
        proposed_by: Option<&Bound<'_, PyAny>>,
        extraction_schema: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let effect_class = EffectClass::parse(effect_class).ok_or_else(|| {
            PyValueError::new_err("effect_class must be read_only, idempotent or irreversible")
        })?;
        let req = EffectRequest {
            task_path: task_path.into(),
            effect_kind: effect_kind.into(),
            target: target.into(),
            args: to_json(args)?,
            effect_class,
            mocked,
            account,
            cost: cost_from(cost)?,
            inputs: match inputs {
                Some(i) => input_refs(&to_json(i)?)?,
                None => vec![],
            },
            arg_sources: arg_sources_from(arg_sources)?,
            capability,
            output_label: match output_label {
                Some(o) if !o.is_none() => {
                    Some(from_json::<LabelSpec>(to_json(o)?, "output label")?)
                }
                _ => None,
            },
            manifest_digest,
            host_approval,
            proposed_by: match proposed_by {
                Some(p) if !p.is_none() => Some(input_ref(&to_json(p)?)?),
                _ => None,
            },
            extract_schema: match extraction_schema {
                Some(s) if !s.is_none() => Some(to_json(s)?),
                _ => None,
            },
            now_ms,
        };
        let proposal = py.detach(|| self.with(|k| k.propose(run_id, req)))?;
        proposal_dict(py, proposal)
    }

    /// A human's decision on a pending approval. Returns the resulting proposal.
    #[pyo3(signature = (run_id, approval_id, approve, by="", reason="", now_ms=0))]
    #[allow(clippy::too_many_arguments)]
    fn decide<'py>(
        &self,
        py: Python<'py>,
        run_id: &str,
        approval_id: &str,
        approve: bool,
        by: &str,
        reason: &str,
        now_ms: u64,
    ) -> PyResult<Bound<'py, PyDict>> {
        let d = ApprovalDecision {
            approve,
            by: by.into(),
            reason: reason.into(),
        };
        let p = py.detach(|| self.with(|k| k.decide(run_id, approval_id, d, now_ms)))?;
        proposal_dict(py, p)
    }

    /// Supply a decision for a paused run's approval, applied when the call is reached again.
    #[pyo3(signature = (run_id, approval_id, approve, by="", reason=""))]
    fn supply_decision(
        &self,
        run_id: &str,
        approval_id: &str,
        approve: bool,
        by: &str,
        reason: &str,
    ) -> PyResult<()> {
        let d = ApprovalDecision {
            approve,
            by: by.into(),
            reason: reason.into(),
        };
        self.with(|k| k.supply_decision(run_id, approval_id, d))
    }

    /// Reopen a crashed, paused or in-doubt run. Returns its recorded input.
    #[pyo3(signature = (run_id, code_version=None, allow_code_change=false, now_ms=0))]
    fn open_resume<'py>(
        &self,
        py: Python<'py>,
        run_id: &str,
        code_version: Option<String>,
        allow_code_change: bool,
        now_ms: u64,
    ) -> PyResult<Bound<'py, PyAny>> {
        let input = py.detach(|| {
            self.with(|k| k.open_resume(run_id, code_version, allow_code_change, now_ms))
        })?;
        to_py(py, &input)
    }

    /// Settle an in-doubt call during a resume. `committed`: whether it
    /// happened; `value`: its result if it did.
    #[pyo3(signature = (run_id, identity, committed, value=None, by=""))]
    fn resolve_in_doubt<'py>(
        &self,
        py: Python<'py>,
        run_id: &str,
        identity: &str,
        committed: bool,
        value: Option<&Bound<'_, PyAny>>,
        by: &str,
    ) -> PyResult<Bound<'py, PyDict>> {
        let value = if committed {
            Some(value.map(to_json).transpose()?.unwrap_or(Value::Null))
        } else {
            None
        };
        let p = py.detach(|| self.with(|k| k.resolve_in_doubt(run_id, identity, value, by)))?;
        proposal_dict(py, p)
    }

    /// Settle an in-doubt call outside a running session (a person, after checking).
    #[pyo3(signature = (run_id, identity, committed, value=None, by=""))]
    fn resolve_offline(
        &self,
        py: Python<'_>,
        run_id: &str,
        identity: &str,
        committed: bool,
        value: Option<&Bound<'_, PyAny>>,
        by: &str,
    ) -> PyResult<()> {
        let (path, seq) = identity
            .rsplit_once('#')
            .and_then(|(p, n)| n.parse::<u64>().ok().map(|n| (p.to_string(), n)))
            .ok_or_else(|| PyValueError::new_err("identity looks like `root/0/1#3`"))?;
        let id = CallIdentity {
            task_path: path,
            seq,
        };
        let value = if committed {
            Some(value.map(to_json).transpose()?.unwrap_or(Value::Null))
        } else {
            None
        };
        py.detach(|| self.with(|k| k.resolve_offline(run_id, &id, value, by)))
    }

    /// Calls that no longer matched during a resume with allow_code_change.
    fn mismatches(&self, run_id: &str) -> PyResult<Vec<String>> {
        self.with(|k| k.mismatches(run_id))
    }

    /// Record a successful outcome. Returns the value's ID.
    #[pyo3(signature = (run_id, effect_id, value, usage=None))]
    fn complete_ok(
        &self,
        py: Python<'_>,
        run_id: &str,
        effect_id: u64,
        value: &Bound<'_, PyAny>,
        usage: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<u64> {
        let value = to_json(value)?;
        let usage = usage_from(usage)?;
        let id = py.detach(|| {
            self.with(|k| k.complete(run_id, effect_id, Outcome::Ok { value }, usage))
        })?;
        Ok(id.expect("ok outcomes always store a value"))
    }

    /// Record a failed outcome.
    #[pyo3(signature = (run_id, effect_id, error_type, message, usage=None))]
    fn complete_error(
        &self,
        py: Python<'_>,
        run_id: &str,
        effect_id: u64,
        error_type: &str,
        message: &str,
        usage: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let outcome = Outcome::Error {
            error_type: error_type.into(),
            message: message.into(),
        };
        let usage = usage_from(usage)?;
        py.detach(|| self.with(|k| k.complete(run_id, effect_id, outcome, usage)))?;
        Ok(())
    }

    /// Start a sub-run carved from `parent`'s budget. Returns its account ID.
    #[pyo3(signature = (run_id, task_path, parent, budget, capabilities=Vec::new()))]
    fn spawn(
        &self,
        py: Python<'_>,
        run_id: &str,
        task_path: &str,
        parent: u32,
        budget: &Bound<'_, PyAny>,
        capabilities: Vec<u32>,
    ) -> PyResult<u32> {
        let budget = budget_from(Some(budget))?;
        py.detach(|| self.with(|k| k.spawn(run_id, task_path, parent, budget, &capabilities)))
    }

    /// Grant a tool. Returns the capability ID.
    #[pyo3(signature = (run_id, account, tool, manifest_digest=None))]
    fn grant(
        &self,
        py: Python<'_>,
        run_id: &str,
        account: u32,
        tool: &str,
        manifest_digest: Option<String>,
    ) -> PyResult<u32> {
        py.detach(|| self.with(|k| k.grant(run_id, account, tool, manifest_digest)))
    }

    /// A narrower copy of a capability. `constraints` is `{arg: [constraint, ...]}`.
    #[pyo3(signature = (run_id, account, capability, max_calls=None, expires_ms=None, constraints=None))]
    #[allow(clippy::too_many_arguments)]
    fn narrow(
        &self,
        py: Python<'_>,
        run_id: &str,
        account: u32,
        capability: u32,
        max_calls: Option<u32>,
        expires_ms: Option<u64>,
        constraints: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<u32> {
        let constraints: BTreeMap<String, Vec<Constraint>> = match constraints {
            Some(c) => from_json(to_json(c)?, "constraints")?,
            None => BTreeMap::new(),
        };
        let n = Narrowing {
            max_calls,
            expires_ms,
            constraints,
        };
        py.detach(|| self.with(|k| k.narrow(run_id, account, capability, n)))
    }

    /// Read a value as agent code: raises the account's context label (journaled).
    #[pyo3(signature = (run_id, account, value_id, field=None))]
    fn reveal<'py>(
        &self,
        py: Python<'py>,
        run_id: &str,
        account: u32,
        value_id: u64,
        field: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let r = InputRef { value_id, field };
        let value = py.detach(|| self.with(|k| k.reveal(run_id, account, &r)))?;
        to_py(py, &value)
    }

    /// Read a value for the host library itself, without changing labels.
    #[pyo3(signature = (run_id, value_id, field=None))]
    fn value<'py>(
        &self,
        py: Python<'py>,
        run_id: &str,
        value_id: u64,
        field: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let value = self.with(|k| k.value(run_id, &InputRef { value_id, field }))?;
        to_py(py, &value)
    }

    #[pyo3(signature = (run_id, value_id, field=None))]
    fn label<'py>(
        &self,
        py: Python<'py>,
        run_id: &str,
        value_id: u64,
        field: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let label = self.with(|k| k.label(run_id, &InputRef { value_id, field }))?;
        to_py(py, &serde_json::to_value(&label).expect("labels serialize"))
    }

    /// Endorse the value at `rest` (keys or indexes) inside `value_id[field]`.
    #[pyo3(signature = (run_id, account, value_id, field, rest, evidence, reason))]
    #[allow(clippy::too_many_arguments)]
    fn endorse(
        &self,
        py: Python<'_>,
        run_id: &str,
        account: u32,
        value_id: u64,
        field: Option<String>,
        rest: &Bound<'_, PyAny>,
        evidence: Option<u64>,
        reason: &str,
    ) -> PyResult<u64> {
        let r = InputRef { value_id, field };
        let rest = to_json(rest)?.as_array().cloned().unwrap_or_default();
        py.detach(|| self.with(|k| k.endorse(run_id, account, &r, &rest, evidence, reason)))
    }

    #[pyo3(signature = (run_id, account, value_id, field, rest, readers, reason))]
    #[allow(clippy::too_many_arguments)]
    fn declassify(
        &self,
        py: Python<'_>,
        run_id: &str,
        account: u32,
        value_id: u64,
        field: Option<String>,
        rest: &Bound<'_, PyAny>,
        readers: &Bound<'_, PyAny>,
        reason: &str,
    ) -> PyResult<u64> {
        let readers: Readers = from_json(to_json(readers)?, "readers")?;
        let r = InputRef { value_id, field };
        let rest = to_json(rest)?.as_array().cloned().unwrap_or_default();
        py.detach(|| self.with(|k| k.declassify(run_id, account, &r, &rest, readers, reason)))
    }

    /// End a sub-run. Returns what it spent.
    fn end_sub_run<'py>(
        &self,
        py: Python<'py>,
        run_id: &str,
        account: u32,
    ) -> PyResult<Bound<'py, PyAny>> {
        let spent = py.detach(|| self.with(|k| k.end_sub_run(run_id, account)))?;
        to_py(py, &cost_json(&spent))
    }

    /// Remaining budget, spend and deadline for an account.
    fn account_status<'py>(
        &self,
        py: Python<'py>,
        run_id: &str,
        account: u32,
    ) -> PyResult<Bound<'py, PyAny>> {
        let status = self.with(|k| k.account_status(run_id, account))?;
        to_py(py, &status_json(&status))
    }

    /// Finish a run. Returns what it spent in total.
    #[pyo3(signature = (run_id, status, output=None, error=None))]
    fn end_run<'py>(
        &self,
        py: Python<'py>,
        run_id: &str,
        status: &str,
        output: Option<&Bound<'_, PyAny>>,
        error: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let output = output.map(to_json).transpose()?;
        let spent = py.detach(|| self.with(|k| k.end_run(run_id, status, output, error)))?;
        to_py(py, &cost_json(&spent))
    }

    fn close(&self, run_id: &str) {
        self.inner.lock().unwrap().close(run_id);
    }

    /// A run's journal entries as dicts, after checking the hash chain.
    fn entries<'py>(&self, py: Python<'py>, run_id: &str) -> PyResult<Bound<'py, PyList>> {
        let entries = self.with(|k| k.entries(run_id))?;
        let list = PyList::empty(py);
        for e in entries {
            let body = serde_json::to_value(&e.entry)
                .map_err(|err| JacklineError::new_err(err.to_string()))?;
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

/// What a model is told when a call with this refusal code is refused.
#[pyfunction]
fn model_message(code: &str) -> &'static str {
    jackline_core::kernel::model_message(code)
}

/// The canonical digest of a tool manifest (name, description, schema), for pinning.
#[pyfunction]
fn manifest_digest(manifest: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(hex(&jackline_core::canonical::digest(&to_json(manifest)?)))
}

/// Validate a quarantined extraction result against its JSON schema.
#[pyfunction]
fn validate_extraction<'py>(
    py: Python<'py>,
    schema: &Bound<'_, PyAny>,
    value: &Bound<'_, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let schema = to_json(schema)?;
    let value = to_json(value)?;
    let parsed = jackline_core::ExtractionSchema::new(&schema).map_err(PyValueError::new_err)?;
    let out = parsed.validate(&value).map_err(PyValueError::new_err)?;
    to_py(py, &out)
}

#[pymodule]
fn _jackline(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add_class::<Kernel>()?;
    m.add_function(wrap_pyfunction!(manifest_digest, m)?)?;
    m.add_function(wrap_pyfunction!(model_message, m)?)?;
    m.add_function(wrap_pyfunction!(validate_extraction, m)?)?;
    m.add("JacklineError", py.get_type::<JacklineError>())?;
    m.add("Divergence", py.get_type::<Divergence>())?;
    m.add("RunExists", py.get_type::<RunExists>())?;
    m.add("RunNotFound", py.get_type::<RunNotFound>())?;
    m.add("JournalTampered", py.get_type::<JournalTampered>())?;
    m.add("KernelRefused", py.get_type::<KernelRefused>())?;
    m.add("CodeChanged", py.get_type::<CodeChanged>())?;
    m.add("RunFinished", py.get_type::<RunFinished>())?;
    m.add("__version__", jackline_core::kernel::JACKLINE_VERSION)?;
    m.add(
        "PRICE_TABLE_VERSION",
        jackline_core::pricing::PRICE_TABLE_VERSION,
    )?;
    Ok(())
}
