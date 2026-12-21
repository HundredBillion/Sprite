from __future__ import annotations

import argparse
import dataclasses
import math
import signal
import sys
import threading
import time
from pathlib import Path
from typing import Any, List, Optional, Sequence

_E2E_ROOT = Path(__file__).resolve().parent
if str(_E2E_ROOT) not in sys.path:
    sys.path.insert(0, str(_E2E_ROOT))

from lib.cargo import CapabilityProbe, CargoRunner
from lib.probe import ProbeRunner
from lib.registry import (
    PHASE_ORDER,
    VALID_FEATURES,
    VALID_PHASES,
    CaseOutcome,
    CaseRegistry,
    E2ECase,
    E2EContext,
    RegistryError,
    discover_suites,
)
from lib.report import CaseResult, build_report, format_text_report, write_json_report


class _CaseTimeoutError(BaseException):
    """Raised by SIGALRM watchdog when an E2E case exceeds `--timeout`."""


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="tests/e2e/run.py",
        description="Opaque-box E2E test runner for Sprite GPUI (sprite-ui & sprite-app).",
    )
    parser.add_argument(
        "--tier",
        choices=("1", "2", "3", "4", "all"),
        default="all",
        help="Filter cases by test tier (1..4 or all).",
    )
    parser.add_argument(
        "--feature",
        choices=VALID_FEATURES,
        default=None,
        help="Filter cases by feature ID (F1..F13).",
    )
    parser.add_argument(
        "--phase",
        choices=VALID_PHASES,
        default="m5",
        help="Target workspace phase (m0..m5). Default: m5.",
    )
    mode_group = parser.add_mutually_exclusive_group()
    mode_group.add_argument(
        "--available",
        action="store_true",
        help="Skip/block cases whose phase or host tools are unavailable; fail only on failures.",
    )
    mode_group.add_argument(
        "--strict",
        action="store_true",
        help="Require total > 0 and 100%% passing cases (no skipped or blocked).",
    )
    parser.add_argument(
        "--json",
        dest="json_path",
        type=Path,
        default=None,
        help="Write Schema-v1 JSON report to this file path.",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=120.0,
        help="Per-case timeout in seconds (must be > 0). Default: 120.0.",
    )
    parser.add_argument(
        "--list",
        action="store_true",
        help="List matching E2E test cases and exit 0.",
    )
    parser.add_argument(
        "-v",
        "--verbose",
        action="store_true",
        help="Print details for passing cases as well as failures/skips/blocks.",
    )
    parser.add_argument(
        "--suites-dir",
        type=Path,
        default=_E2E_ROOT / "suites",
        help="Directory containing E2E suite modules (default: tests/e2e/suites).",
    )
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=_E2E_ROOT.parent.parent,
        help="Path to Sprite-gpui repository root.",
    )
    return parser


def _run_case_with_timeout(case: E2ECase, ctx: E2EContext, timeout_secs: float) -> CaseOutcome:
    assert case.fn is not None
    use_alarm = (
        math.isfinite(timeout_secs)
        and timeout_secs > 0
        and hasattr(signal, "SIGALRM")
        and hasattr(signal, "setitimer")
        and threading.current_thread() is threading.main_thread()
    )
    if not use_alarm:
        outcome = case.fn(ctx)
        if not isinstance(outcome, CaseOutcome):
            raise TypeError(
                f"Case {case.id!r} returned {type(outcome).__name__}, expected CaseOutcome"
            )
        return outcome

    def _on_alarm(signum: int, frame: Any) -> None:
        raise _CaseTimeoutError(f"Case {case.id!r} exceeded timeout ({timeout_secs:.1f}s)")

    prev_handler = signal.getsignal(signal.SIGALRM)
    signal.signal(signal.SIGALRM, _on_alarm)
    signal.setitimer(signal.ITIMER_REAL, timeout_secs)
    try:
        outcome = case.fn(ctx)
        if not isinstance(outcome, CaseOutcome):
            raise TypeError(
                f"Case {case.id!r} returned {type(outcome).__name__}, expected CaseOutcome"
            )
        return outcome
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0.0)
        signal.signal(signal.SIGALRM, prev_handler)


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(list(argv) if argv is not None else None)

    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error(f"--timeout must be a finite number > 0 (got {args.timeout})")

    repo_root = Path(args.repo_root).resolve()
    suites_dir = Path(args.suites_dir)
    if not suites_dir.is_absolute():
        suites_dir = Path.cwd() / suites_dir

    try:
        registry = discover_suites(suites_dir, CaseRegistry())
    except RegistryError as exc:
        print(f"registry error: {exc}", file=sys.stderr)
        return 2

    tier_filter: Optional[int] = None if args.tier == "all" else int(args.tier)
    selected = registry.filter(tier=tier_filter, feature=args.feature)

    if args.list:
        for case in selected:
            tags = ",".join(case.tags) if case.tags else "-"
            print(
                f"{case.id}\t{case.feature}\tT{case.tier}\t{case.min_phase}\t{tags}\t{case.description}"
            )
        print(f"Total listed: {len(selected)}")
        return 0

    if args.strict:
        strict = True
    elif args.available:
        strict = False
    else:
        strict = args.phase == "m5"

    cargo = CargoRunner(repo_root, default_timeout=args.timeout)
    probe = ProbeRunner(repo_root, default_timeout=args.timeout)
    cap_probe = CapabilityProbe(cargo)
    caps = cap_probe.probe() if selected else None

    ctx = E2EContext(
        repo_root=repo_root,
        cargo=cargo,
        capabilities=caps,
        probe=probe,
        timeout=args.timeout,
        verbose=args.verbose,
        phase=args.phase,
        strict=strict,
    )

    run_started = time.monotonic()
    results: List[CaseResult] = []
    target_phase_rank = PHASE_ORDER[args.phase]

    for case in selected:
        case_started = time.monotonic()
        if PHASE_ORDER[case.min_phase] > target_phase_rank:
            outcome = CaseOutcome(
                status="skipped",
                detail=f"requires phase {case.min_phase} (running --phase {args.phase})",
            )
        else:
            effective_timeout = max(args.timeout, case.min_timeout or 0.0)
            if effective_timeout != ctx.timeout:
                case_cargo = CargoRunner(
                    cargo.repo_root,
                    locked=cargo.locked,
                    offline=cargo.offline,
                    default_timeout=effective_timeout,
                )
                case_probe = ProbeRunner(
                    probe.repo_root,
                    target_dir=probe.target_dir,
                    toolchain=probe.toolchain,
                    crate_prefix=probe.crate_prefix,
                    default_timeout=effective_timeout,
                )
                case_ctx = dataclasses.replace(
                    ctx,
                    cargo=case_cargo,
                    probe=case_probe,
                    timeout=effective_timeout,
                )
            else:
                case_ctx = dataclasses.replace(ctx, timeout=effective_timeout)
            try:
                outcome = _run_case_with_timeout(case, case_ctx, effective_timeout)
            except _CaseTimeoutError as exc:
                outcome = CaseOutcome(status="failed", detail=str(exc))
            except Exception as exc:
                outcome = CaseOutcome(
                    status="failed",
                    detail=f"Unhandled {type(exc).__name__}: {exc}",
                )

        case_elapsed_ms = (time.monotonic() - case_started) * 1000.0
        results.append(
            CaseResult(
                id=case.id,
                feature=case.feature,
                tier=case.tier,
                min_phase=case.min_phase,
                description=case.description,
                status=outcome.status,
                detail=outcome.detail,
                duration_ms=case_elapsed_ms,
                tags=list(case.tags),
                metrics=outcome.metrics,
            )
        )

    total_elapsed_ms = (time.monotonic() - run_started) * 1000.0
    report = build_report(
        results,
        phase=args.phase,
        strict=strict,
        duration_ms=total_elapsed_ms,
    )

    if args.json_path is not None:
        write_json_report(report, args.json_path)

    print(format_text_report(report, verbose=args.verbose))

    summary = report["summary"]
    if strict:
        ok = (
            summary["total"] > 0
            and summary["failed"] == 0
            and summary["skipped"] == 0
            and summary["blocked"] == 0
        )
        return 0 if ok else 1

    return 0 if summary["failed"] == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
