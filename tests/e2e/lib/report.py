from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Dict, List, Mapping, Optional, Sequence

from .registry import VALID_FEATURES, VALID_STATUSES, VALID_TIERS


@dataclass
class CaseResult:
    id: str
    feature: str
    tier: int
    min_phase: str
    description: str
    status: str
    detail: str
    duration_ms: float
    tags: List[str]
    metrics: Optional[Dict[str, Any]] = None

    def to_dict(self) -> Dict[str, Any]:
        payload: Dict[str, Any] = {
            "id": self.id,
            "feature": self.feature,
            "tier": self.tier,
            "min_phase": self.min_phase,
            "description": self.description,
            "status": self.status,
            "detail": self.detail,
            "duration_ms": round(self.duration_ms, 2),
            "tags": list(self.tags),
        }
        if self.metrics is not None:
            payload["metrics"] = self.metrics
        return payload


def _empty_bucket() -> Dict[str, int]:
    bucket: Dict[str, int] = {"total": 0}
    for status in VALID_STATUSES:
        bucket[status] = 0
    return bucket


def build_report(
    results: Sequence[CaseResult],
    *,
    phase: str,
    strict: bool,
    duration_ms: float,
) -> Dict[str, Any]:
    summary = _empty_bucket()
    tier_counts: Dict[str, Dict[str, int]] = {str(t): _empty_bucket() for t in VALID_TIERS}
    feature_counts: Dict[str, Dict[str, int]] = {f: _empty_bucket() for f in VALID_FEATURES}

    for res in results:
        status = res.status
        if status not in VALID_STATUSES:
            raise ValueError(f"Unknown status in CaseResult: {status!r}")
        summary["total"] += 1
        summary[status] += 1

        tier_key = str(res.tier)
        if tier_key not in tier_counts:
            tier_counts[tier_key] = _empty_bucket()
        tier_counts[tier_key]["total"] += 1
        tier_counts[tier_key][status] += 1

        if res.feature not in feature_counts:
            feature_counts[res.feature] = _empty_bucket()
        feature_counts[res.feature]["total"] += 1
        feature_counts[res.feature][status] += 1

    return {
        "schema": 1,
        "phase": phase,
        "strict": strict,
        "duration_ms": round(duration_ms, 2),
        "summary": summary,
        "tier_counts": tier_counts,
        "feature_counts": feature_counts,
        "cases": [res.to_dict() for res in results],
    }


def format_text_report(report: Mapping[str, Any], *, verbose: bool = False) -> str:
    summary = report["summary"]
    lines: List[str] = [
        (
            f"Sprite E2E Report (schema={report['schema']}, phase={report['phase']}, "
            f"mode={'strict' if report['strict'] else 'available'}, "
            f"duration={report['duration_ms']:.1f}ms)"
        ),
        (
            f"Summary: total={summary['total']} passed={summary['passed']} "
            f"failed={summary['failed']} skipped={summary['skipped']} blocked={summary['blocked']}"
        ),
    ]

    cases = report.get("cases", [])
    for case in cases:
        status = case["status"]
        if not verbose and status == "passed":
            continue
        detail = f" — {case['detail']}" if case.get("detail") else ""
        lines.append(
            f"  [{status.upper()}] {case['id']} ({case['feature']}/T{case['tier']}, "
            f"{case['duration_ms']:.1f}ms){detail}"
        )

    return "\n".join(lines)


def write_json_report(report: Mapping[str, Any], path: Path) -> Path:
    out_path = Path(path)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return out_path
