from __future__ import annotations

"""E2E test suite discovery package.

Suite modules placed in this directory (any `*.py` file not starting with `_`)
are discovered automatically by `lib.registry.discover_suites()` and `run.py`.

Each suite module MUST expose one of:
1. `register_cases(registry: CaseRegistry) -> None`
2. `CASES: List[E2ECase]`
"""
