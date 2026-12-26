"""Operations examples stay valid and reference real gateway metrics."""

from __future__ import annotations

import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OPS = ROOT / "examples" / "ops"


def test_prometheus_alerts_reference_exported_metrics():
    text = (OPS / "prometheus-alerts.yml").read_text(encoding="utf-8")
    assert "jackline_gateway_calls_total" in text
    assert "jackline_gateway_cost_usd_total" in text
    assert "jackline_gateway_overhead_seconds_bucket" in text
    assert "groups:" in text and "alert:" in text and "expr:" in text
    # Every custom metric referenced is one the gateway exports.
    imported = {
        "jackline_gateway_calls_total",
        "jackline_gateway_cost_usd_total",
        "jackline_gateway_estimated_cost_usd_total",
        "jackline_gateway_refused_spend_usd_total",
        "jackline_gateway_redactions_total",
        "jackline_gateway_overhead_seconds_bucket",
        "jackline_gateway_upstream_ttfb_seconds_bucket",
    }
    referenced = set(re.findall(r"jackline_gateway_[a-z_]+", text))
    assert referenced <= imported, referenced - imported


def test_grafana_dashboard_is_valid_json_with_expected_metrics():
    dashboard = json.loads((OPS / "grafana-dashboard.json").read_text(encoding="utf-8"))
    assert dashboard["title"] == "Jackline gateway"
    panels = dashboard["panels"]
    assert len(panels) >= 4
    exprs = [target["expr"] for panel in panels for target in panel["targets"]]
    assert any("jackline_gateway_calls_total" in expr for expr in exprs)
    assert any("jackline_gateway_cost_usd_total" in expr for expr in exprs)
    assert any("jackline_gateway_overhead_seconds_bucket" in expr for expr in exprs)
