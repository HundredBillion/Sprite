from __future__ import annotations

import importlib.util
import math
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable, Dict, Iterable, List, Optional, Sequence, Tuple

VALID_FEATURES: Tuple[str, ...] = tuple(f"F{idx}" for idx in range(1, 14))
VALID_TIERS: Tuple[int, ...] = (1, 2, 3, 4)
VALID_PHASES: Tuple[str, ...] = ("m0", "m1", "m2", "m3", "m4", "m5")
PHASE_ORDER: Dict[str, int] = {phase: idx for idx, phase in enumerate(VALID_PHASES)}
VALID_STATUSES: Tuple[str, ...] = ("passed", "failed", "skipped", "blocked")


class RegistryError(ValueError):
    """Raised when an E2E test case or suite registration is invalid."""


@dataclass
class CaseOutcome:
    status: str
    detail: str = ""
    metrics: Optional[Dict[str, Any]] = None

    def __post_init__(self) -> None:
        if self.status not in VALID_STATUSES:
            raise RegistryError(
                f"Invalid CaseOutcome status {self.status!r}; expected one of {VALID_STATUSES}"
            )
        if self.metrics is not None and not isinstance(self.metrics, dict):
            raise RegistryError("CaseOutcome.metrics must be a dict or None")


@dataclass
class E2EContext:
    repo_root: Path
    cargo: Any
    capabilities: Any
    probe: Any
    timeout: float = 120.0
    verbose: bool = False
    phase: str = "m5"
    strict: bool = False

    def make_env(self, **kwargs: Any) -> Any:
        from .env import IsolatedEnv

        return IsolatedEnv(self.repo_root, **kwargs)


@dataclass
class E2ECase:
    id: str
    feature: str
    tier: int
    min_phase: str
    description: str
    tags: Tuple[str, ...] = field(default_factory=tuple)
    fn: Optional[Callable[[E2EContext], CaseOutcome]] = None
    min_timeout: Optional[float] = None

    def __post_init__(self) -> None:
        if not isinstance(self.id, str) or not self.id.strip():
            raise RegistryError("E2ECase.id must be a non-empty string")
        if self.feature not in VALID_FEATURES:
            raise RegistryError(
                f"E2ECase {self.id!r} has invalid feature {self.feature!r}; "
                f"expected one of {VALID_FEATURES}"
            )
        if isinstance(self.tier, bool) or self.tier not in VALID_TIERS:
            raise RegistryError(
                f"E2ECase {self.id!r} has invalid tier {self.tier!r}; "
                f"expected one of {VALID_TIERS}"
            )
        if self.min_phase not in VALID_PHASES:
            raise RegistryError(
                f"E2ECase {self.id!r} has invalid min_phase {self.min_phase!r}; "
                f"expected one of {VALID_PHASES}"
            )
        if not isinstance(self.description, str) or not self.description.strip():
            raise RegistryError(f"E2ECase {self.id!r} must have a non-empty description")
        if not callable(self.fn):
            raise RegistryError(f"E2ECase {self.id!r} must provide a callable fn")
        if self.min_timeout is not None:
            if (
                isinstance(self.min_timeout, bool)
                or not isinstance(self.min_timeout, (int, float))
                or not math.isfinite(float(self.min_timeout))
                or float(self.min_timeout) <= 0.0
            ):
                raise RegistryError(
                    f"E2ECase {self.id!r} has invalid min_timeout {self.min_timeout!r}; "
                    "expected a finite number > 0 or None"
                )
            self.min_timeout = float(self.min_timeout)
        self.tags = tuple(str(tag) for tag in self.tags)


class CaseRegistry:
    """In-memory registry for discovered E2ECase definitions."""

    def __init__(self) -> None:
        self._cases: Dict[str, E2ECase] = {}

    def register(self, case: E2ECase) -> E2ECase:
        if not isinstance(case, E2ECase):
            raise RegistryError(f"Expected E2ECase, got {type(case).__name__}")
        if case.id in self._cases:
            raise RegistryError(f"Duplicate E2ECase id: {case.id!r}")
        self._cases[case.id] = case
        return case

    def extend(self, cases: Iterable[E2ECase]) -> None:
        for case in cases:
            self.register(case)

    def case(
        self,
        *,
        id: str,
        feature: str,
        tier: int,
        min_phase: str,
        description: str,
        tags: Sequence[str] = (),
        min_timeout: Optional[float] = None,
    ) -> Callable[[Callable[[E2EContext], CaseOutcome]], Callable[[E2EContext], CaseOutcome]]:
        def decorator(
            fn: Callable[[E2EContext], CaseOutcome],
        ) -> Callable[[E2EContext], CaseOutcome]:
            self.register(
                E2ECase(
                    id=id,
                    feature=feature,
                    tier=tier,
                    min_phase=min_phase,
                    description=description,
                    tags=tuple(tags),
                    fn=fn,
                    min_timeout=min_timeout,
                )
            )
            return fn

        return decorator

    def get(self, case_id: str) -> Optional[E2ECase]:
        return self._cases.get(case_id)

    def all_cases(self) -> List[E2ECase]:
        return list(self._cases.values())

    def __len__(self) -> int:
        return len(self._cases)

    def filter(
        self,
        *,
        tier: Optional[int] = None,
        feature: Optional[str] = None,
        phase: Optional[str] = None,
        tags: Optional[Sequence[str]] = None,
    ) -> List[E2ECase]:
        if tier is not None and (isinstance(tier, bool) or tier not in VALID_TIERS):
            raise RegistryError(f"Invalid tier filter {tier!r}; expected one of {VALID_TIERS}")
        if feature is not None and feature not in VALID_FEATURES:
            raise RegistryError(
                f"Invalid feature filter {feature!r}; expected one of {VALID_FEATURES}"
            )
        if phase is not None and phase not in VALID_PHASES:
            raise RegistryError(
                f"Invalid phase filter {phase!r}; expected one of {VALID_PHASES}"
            )
        required_tags = set(tags) if tags else set()
        result: List[E2ECase] = []
        for item in self._cases.values():
            if tier is not None and item.tier != tier:
                continue
            if feature is not None and item.feature != feature:
                continue
            if phase is not None and PHASE_ORDER[item.min_phase] > PHASE_ORDER[phase]:
                continue
            if required_tags and not required_tags.issubset(set(item.tags)):
                continue
            result.append(item)
        return result


_DISCOVERY_COUNTER = 0


def discover_suites(
    suites_dir: Path,
    registry: Optional[CaseRegistry] = None,
) -> CaseRegistry:
    """Discover and load suite modules in `suites_dir`.

    Each non-underscore `*.py` file must define either `register_cases(registry)`
    or `CASES` (an iterable of `E2ECase`).
    """
    global _DISCOVERY_COUNTER
    target_dir = Path(suites_dir)
    if not target_dir.is_dir():
        raise RegistryError(f"Suites directory does not exist: {target_dir}")

    reg = registry if registry is not None else CaseRegistry()
    suite_files = sorted(
        path for path in target_dir.iterdir() if path.is_file() and path.suffix == ".py" and not path.name.startswith("_")
    )
    for suite_path in suite_files:
        _DISCOVERY_COUNTER += 1
        module_name = f"_sprite_e2e_suite_{_DISCOVERY_COUNTER}_{suite_path.stem}"
        spec = importlib.util.spec_from_file_location(module_name, str(suite_path))
        if spec is None or spec.loader is None:
            raise RegistryError(f"Unable to create import spec for suite: {suite_path}")
        module = importlib.util.module_from_spec(spec)
        try:
            spec.loader.exec_module(module)
        except RegistryError:
            raise
        except Exception as exc:
            raise RegistryError(f"Failed to import suite {suite_path}: {exc}") from exc

        register_fn = getattr(module, "register_cases", None)
        if callable(register_fn):
            before = len(reg)
            try:
                register_fn(reg)
            except RegistryError:
                raise
            except Exception as exc:
                raise RegistryError(
                    f"register_cases() failed in suite {suite_path}: {exc}"
                ) from exc
            if len(reg) == before and hasattr(module, "CASES"):
                reg.extend(getattr(module, "CASES"))
        elif hasattr(module, "CASES"):
            cases = getattr(module, "CASES")
            if isinstance(cases, (str, bytes)) or not isinstance(cases, Iterable):
                raise RegistryError(f"CASES in suite {suite_path} must be an iterable of E2ECase")
            reg.extend(cases)
        else:
            raise RegistryError(
                f"Suite {suite_path} must define register_cases(registry) or CASES"
            )
    return reg
