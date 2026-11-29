# Remaining candidate fixes

## Problem Statement

Five audit candidates now have either a reproduced failure or a demonstrated production call path. Native application termination can bypass the Sprite Window cleanup coordinator; newly launched panes can inherit another window's unavailable capability; compact SVG filters spend substantial synchronous raster time; the distribution recipe can mislabel later Git sources; and rejected child-waiter creation loses a launched child.

## Solution

Preserve established ownership and correct the seams where it is lost. Native quit must consult the same window coordinator before teardown. Pane launches explicitly clear absent window credentials. Raster admission accounts for filter work, alongside existing bitmap limits. Fixed-version packages select their corresponding release tag. Startup retains the child until a waiter owns it and performs bounded cleanup if that handoff fails, reporting when the deadline prevents completion.

## User Stories

1. As a user quitting through the native application menu, I want the existing confirmation and cleanup rules to apply before my window disappears.
2. As a user closing panes before quitting, I want already-started cleanup and remaining panes to finish together.
3. As a user launching nested Sprite Terminal with observation disabled, I want its child tools to report that observation is unavailable instead of reading the parent window.
4. As a user whose new window cannot open a listener, I want its children to receive no automatic credentials for another window.
5. As a Surface author, I want ordinary SVG icons and modest filters to remain supported while excessively costly filters are omitted predictably.
6. As a distribution maintainer, I want a package's version label to identify the fetched release source.
7. As a user encountering resource exhaustion during startup, I want the failed pane to clean and reap its child under the normal bounded shutdown policy, and report an incomplete cleanup if the operating system prevents completion.
8. As a Surface author, I want invalid primitive geometry to be refused before renderer integer conversion. The pre-existing source-confirmed sibling SPR-029 is covered by the same SVG admission correction; an executed application crash is not claimed.

## Implementation Decisions

- Preserve the existing worker, event mailbox, ordinary-session ownership, pending Pane cleanup, latest-value retry, native text provenance and optional Croft policy.
- A cancellable native quit-request hook precedes irreversible GPUI shutdown. No registered gate preserves GPUI's previous acceptance behavior. The current product creates one Sprite Window; this work does not add multiwindow support.
- Native termination returns to the normal event loop while confirmation or cleanup is pending. The coordinator allows the follow-up termination only after cleanup completes. Repeated requests cannot initiate cleanup twice.
- App-owned endpoint and pane identity variables are initialized to empty overrides at the shared pane factory, then actual local endpoint exports replace them. Existing CLI readers already interpret empty credentials as unavailable. The generic terminal environment interface stays unchanged.
- SVG filter admission uses a conservative, precisely defined weighted model of isolated source-layer and transformed filter-region area. The sum must not exceed 1,048,576 weighted filter admission units per decode. Merge inputs count independently. Oversized/nonfinite filter regions are refused before resvg allocation. The existing 4096 dimension, 16MiB bitmap and 64MiB cache limits remain.
- This is a deterministic admission-model bound, not a literal operation count, wall-clock deadline, universal SVG sandbox or complete parser/intermediate/process memory guarantee. Filter-free SVG compatibility is preserved. Modest supported filters on ordinary rendered groups remain accepted; initially refuse variable-work convolution, morphology, turbulence and filtered special contexts (patterns, feImage, embedded SVG and other subroots) until context-aware accounting exists. Parsing/font/path costs before admission remain unbounded by this policy.
- Distribution sources use `#tag=v$pkgver`. Missing tags fail retrieval instead of falling back to HEAD. Tags are release references, not immutable signed commit guarantees; existing release-tag validation remains responsible for version agreement.
- Child startup ownership persists until waiter creation succeeds. Failed handoff uses existing session-scoped bounded shutdown and direct-child reaping off the GPUI thread. Post-launch missing metadata must use the same ownership guard where possible.
- Candidate fixes stay separate from the authorized PR52 merge resolution. Do not commit or publish this candidate branch during implementation.

## Testing Decisions

- Baseline is merged master a303969: 833 passed, zero failed, two optional ignored.
- Capture red and green evidence for actual child launch/environment, public session startup failure, real makepkg source retrieval, real image cache decoder and headless native quit-request coordination.
- Use isolated subprocesses for process-wide environment changes, and safe bounded owned-child fault fixtures. Never interact with the user's desktop or signal unrelated processes.
- Performance timing motivates the filter admission policy; regression assertions test deterministic admission and actual caches, not machine-specific latency thresholds.
- Native Cocoa scheduling cannot be run on this Linux host. Portable callback tests and pinned-source checks are evidence for their stated scope; require macOS qualification separately.

## Out of Scope

New authentication policy, removing copied parent credentials from arbitrary descendant programs, a global process supervisor, asynchronous SVG service, whole-SVG CPU/memory sandbox, package signing, publication, or redesigning Pane cleanup ownership.

## Further Notes

Use candidate IDs GAP-C01–05 for provenance. Stable confirmed mappings are C01→SPR-024, C02→SPR-025, C03→SPR-026, C04→SPR-027 and C05→SPR-028; the SVG primitive sibling is SPR-029. Record evidence and limitations in the candidate audit. Routine design/planning/review stages are preapproved by the user's AGENTS.md preference.

Remote synchronization: original candidate investigation baseline a303969; after the user merged PR52 and requested all remote changes, the worktree fast-forwarded to f71efed with all42 candidate file contents preserved. Final integrated verification uses f71efed. Candidate work remains uncommitted and unpublished.
