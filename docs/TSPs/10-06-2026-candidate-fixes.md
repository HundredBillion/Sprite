# Remaining candidate fixes Technical Spec

> **For agentic workers:** REQUIRED SUB-SKILL: Use dmi-superpowers:subagent-driven-development or dmi-superpowers:executing-plans to implement this TSP task-by-task. Steps use checkbox syntax for tracking.

**Goal:** Resolve GAP-C01–05 through verified corrections, preserving merged audit invariants.

**Architecture:** Keep existing owners. Correct environment composition and package source selection locally; retain startup ownership through fallible thread handoff; add pre-termination admission to native quit; account filter raster work at the shared decoder.

**Tech Stack:** Rust1.97.1, pinned GPUI0.2.2, resvg/usvg0.45.1, portable-pty0.9.0, Python stdlib, Bash and makepkg.

## Global Constraints

- Baseline a303969, worktree `.worktrees/unconfirmed-candidates`; no candidate branch commit/push/publication.
- Preserve worker/mailbox/session job ownership, pending cleanup, UI admission/retry, text provenance and Croft optional policy.
- No desktop interaction or unrelated process signals. Environment-changing tests run in isolated subprocesses. Bound subprocess and fixture lifetimes.
- Retain final raster bounds 4096/16MiB and cache64MiB. Filter-work limit1,048,576 weighted filter admission units bounds the defined model, not literal operations, a wall-clock deadline or universal SVG resources.
- Distinguish actual exercise from native Cocoa qualification, which remains unavailable locally.
- Independent review after each task; final full diff review and fresh integrated checks. No speculative fixes or new supervisor.

## Version and source decisions

GPUI lock and vendored tree resolve0.2.2, whose native text patch must remain intact. Apple documents `applicationShouldTerminate` returning terminateCancel to return to the normal event loop; `applicationWillTerminate` is too late for cancellation: https://developer.apple.com/documentation/appkit/nsapplication/terminate(_:). Add native request admission, preserve final on_quit semantics and defaults.

The Arch PKGBUILD manual defines Git source `#tag` selection: https://man.archlinux.org/man/PKGBUILD.5.en.html. Actual makepkg retrieval repro `/tmp/sprite-candidate-package-repro.py` selects later HEAD under an old label.

resvg/usvg lock0.45.1; versioned Group/Node/filter APIs: https://docs.rs/usvg/0.45.1/usvg/struct.Group.html and https://docs.rs/usvg/0.45.1/usvg/enum.Node.html. Installed source confirms filter rect transformation before integer raster allocation and Node::subroots for masks/patterns/filter images. Use these actual semantics and run a type/behavior probe before relying on a traversal assumption.

### Task 1: Bind fixed package versions to release sources (SPR-027 / GAP-C04)

**Blocked by:** None.

**Files:** Modify `packaging/PKGBUILD`, `packaging/README.md`, `scripts/test_packaging_automation.py`; update candidate audit.

**Interfaces:** Existing makepkg `source` array and release-managed `pkgver`; no new production interface.

- [x] Add a regression invoking actual makepkg retrieval against a private local Git fixture: released version0.2.2/tagv0.2.2, later HEAD0.2.3, actual recipe with only URL transport redirected. Override preparation/build in fixture to avoid unrelated network/build. Assert fetched Cargo version equals recipe label, and retain retrieval exit status.
- [x] Run the test before the fix; expected mismatch0.2.2 vs0.2.3. Evidence already exists in `/tmp/sprite-candidate-package-red.log`.
- [x] Change source to `source=("git+$url.git#tag=v$pkgver")`; document fixed release source vs local working-tree package. Test missing-tag retrieval refusal and later tag/version selection without changing local recipe semantics.
- [x] Run packaging/release Python suites and Bash syntax; record red/green and source-selection limits. Independent scoped review.

### Task 2: Scope launch capabilities to the owning window (SPR-025 / GAP-C02)

**Blocked by:** None.

**Files:** Modify `crates/sprite-app/src/workspace/pane_factory.rs`; add subprocess regression in workspace tests or `crates/sprite-app/tests`; update domain/audit documentation.

**Interfaces:** `session_environment(Option<&Endpoint>, Option<&SurfaceEndpoint>, TabId, PaneId) -> Vec<(OsString, OsString)>` remains unchanged. Six app-owned variables are `SPRITE_OBSERVATION_SOCKET`, `SPRITE_OBSERVATION_KEY`, `SPRITE_SURFACE_SOCKET`, `SPRITE_SURFACE_KEY`, `SPRITE_TAB`, `SPRITE_PANE`.

- [x] Add meaningful subprocess-isolated regression using real Workspace::new, a real parent pane/broker and bundled CLI. Disabled and failed-listener nested observation must return NoWindow exit3/empty stdout, enabled control must return nested content. Inaccessible runtime base is a regular file, not merely a missing directory. Add Surface credentials/presence controls and verify terminal identity unchanged.
- [x] Run before fix; actual existing `/tmp/sprite-endpoints-probe/capabilities` fails on parent content. Preserve exact process/Cargo filtering and red output.
- [x] Initialize six empty overrides in shared composer, then extend real endpoint exports. No mutation of process environment in production or changes to generic SessionConfig.
- [x] Verify both/single/neither endpoints, existing panes retaining revoked credentials as designed, initial/split/tab callers, and normal identity. Update docs with automatic launch scope rather than invented authorization restrictions. Independent scoped review.

### Task 3: Retain startup ownership through waiter handoff (SPR-028 / GAP-C05)

**Blocked by:** None.

**Files:** Modify `crates/sprite-term/src/worker/start.rs`; add real public-session startup regression and scoped test fixture in `crates/sprite-term/tests/support`; update lifecycle ADR/audit.

**Interfaces:** Keep `start(...) -> Result<Started, SessionError>` and public Session API. Private guarded handoff may retain `Box<dyn portable_pty::Child + Send + Sync>` through thread creation. Use existing captured `SessionProcesses` and `finish_shutdown` policy, with direct-child fallback if scope unavailable.

- [x] Turn the minimized owned-child resource-exhaustion fixture into a bounded public Session regression. It exercises actual spawn_child_waiter failure after child initialization; assert error, bounded join and the controlled fixture child gone/reaped. Fault-free control must exercise normal cleanup. Baseline actual red `/tmp/sprite-c05/root-confirm.log`, exit101.
- [x] Retain the launched child outside the thread closure until successful ownership transfer. On spawn failure recover ownership, clean captured ordinary jobs under existing deadlines while polling Child::try_wait, and reap the controlled direct child. Never call unbounded Child::wait during exceptional cleanup. Report primary startup failure plus incomplete cleanup at deadline instead of claiming universal reaping. Child::kill has its own bounded HUP/KILL grace in portable-pty0.9.0. Cover post-launch missing PID/master descriptor guard paths with retained-child fallback where ownership metadata is unavailable; do not create a fallback helper thread.
- [x] Run startup/lifecycle/job/backpressure tests; confirm exactly-once waiter ownership and bounded off-UI exceptional cleanup. Keep natural-drain start in normal waiter. Independent scoped review.

### Task 4: Admit bounded SVG filter work (SPR-026 / GAP-C03; SPR-029 sibling)

**Blocked by:** None.

**Files:** Modify `crates/sprite-app/src/surface/render.rs` or focused private SVG helper; real decoder/cache and list tests; update ADR0022/domain/audit.

**Interfaces:** `render_svg` and `render_svg_with_budget` signatures remain unchanged. Refusal returns existing None and is cached by actual element/list consumers.

- [x] Add deterministic actual decoder/cache tests using existing compact repeated-filter fixture, modest filtered icon controls, legal list scaling, transformed filter regions and masks/pattern/filter-image subroots. Assert work above limit omitted and failures cached; normal filter-free rasters remain accepted.
- [x] Run high-work fixture before fix; current actual decoder accepts it and synchronously spends substantial time. Existing release measurements are `/tmp/sprite-candidate-svg/root-release-results.log`: approximately472ms for128results512px,7ms at64px. These are CPU comparisons, not native frame measurements.
- [x] Before Pixmap allocation/resvg rendering, use a private supported-filter admission helper. Filter-free Tree::filters().is_empty() keeps previous behavior. For ordinary group filter uses, compute max(actual clipped isolated source-layer integer area, transformed unclipped filter-region integer area), checked and saturating at refusal. Multiply area by explicit conservative admission weights: blend/color matrix/component transfer/composite4, flood2, offset3, Gaussian blur12, drop-shadow20, merge2+2*input_count. Refuse other filter kinds initially, including morphology, convolution, turbulence and lighting. These weights define the model, not exact instruction counts. Sum each rendered use and reject above1,048,576 weighted units. Refuse any filtered special subroot rather than guessing pattern/feImage/nested-image contexts; benign unfiltered subroots remain supported. Limit filtered-document accounting to4096 node/use visits,64 depth,64 primitive uses and128 merge inputs; short-circuit saturation/refusal. Preserve multiplicity of shared filter uses without exponentially expanding definitions. Refuse nonfinite/oversized4096 filter regions before intermediate allocation. Validate resvg's source-layer clipping uses its actual max_bbox(-2w,-2h,5w,5h), and preserve default filter-free rendering. Add unequal-region, reused-definition, special-context refusal and simple icon controls.
- [x] Validate each primitive rectangle and relative clipping translation in the actual application context before resvg integer conversions. Refuse invalid/unrepresentable/over-policy metadata; add actual small-output decoder refusal and checked numeric controls for the source-confirmed SPR-029 sibling.
- [x] Verify small filters at true display scale and actual element/list cache consumers; retain existing raster/cache budgets. Document exact invariant, compatibility refusal and limits: this does not bound all parser/path CPU or every intermediate/process allocation. Independent scoped review.

### Task 5: Route native quit through existing cleanup (SPR-024 / GAP-C01)

**Blocked by:** Tasks 1–4 reviewed (avoid changing GPUI artifact identities during their test loops).

**Files:** GPUI `app.rs`, `platform.rs`, Cocoa `platform.rs`, app main/workspace close gate; exact recorded GPUI patch/integrity tests, new ADR0028 and domain/audit.

**Interfaces:** Add cancellable App quit-request subscription and request evaluation returning bool; default allows quit. Platform trait gets optional request callback with backward-compatible default. Cocoa applicationShouldTerminate invokes admission before applicationWillTerminate; false maps to terminateCancel, true to terminateNow. Expose Workspace native request admission and mark existing shutdown completion ready before its follow-up App::quit.

- [x] Capture baseline actual App::shutdown/Workspace reproduction and existing native-close/shortcut/last-pane controls. Baseline callback bypass red `/tmp/sprite-c01/root-confirm.log` exit101. Ordinary termination path regression must exercise the new native request before irreversible shutdown, rather than pretending forced App::shutdown can be canceled.
- [x] Add headless production-request tests: busy confirmation first request, cleanup pending keeps window and current/removed cleanup alive, repeat request starts no duplicate cleanup, completion allows follow-up exactly once; no gate remains allow by default. Preserve existing cleanup owner and background tasks.
- [x] Implement pre-termination callback without App/state double borrows. Native asynchronous terminate retry only after coordinator ready; no global process registry/supervisor. Product remains single-window. Do not replace the post-termination100ms callback with a false promise of6s await.
- [x] Regenerate exact GPUI archive patch preserving native text edits. Run integrity, native text/source contracts, whole close-gate tests, workspace tests/fmt/clippy. Record native Cocoa compile/runtime qualification pending if unavailable. Independent scoped review.

## Grilling and review checks

- Can empty endpoint overrides be read as real credentials? Existing readers filter empty; verify CLI exit3 rather than merely comparing a vector.
- Does a missing release tag fall back to HEAD? Actual makepkg must fail.
- Can recovering the startup child block forever? Use existing scoped kill escalation and bounded polling/reaping, no pre-signal blocking wait.
- Does SVG traversal cover reused filters and subroots without uncontrolled expansion? Follow actual rendered uses, add multiplicity tests, document limits.
- Can native quit request recursively veto the completion retry? Coordinator readiness must precede retry; final App shutdown remains irreversible by design.
- Does any correction revert merged audit contracts or duplicate an unmerged PR52 fix? Review both branches separately; candidate work never enters PR52 resolution.

## Final verification

- [x] All confirmed IDs resolved with actual failure-path red/green evidence, independently reviewed. Track task progress under this plan's ignored workspace; record actual uncommitted diff identity instead of fictitious commits.
- [x] Fresh locked/offline full workspace tests, first-party fmt, strict clippy, Python suites, exact GPUI integrity, shell syntax, applicable source-policy/type-contract checks.
- [x] Whole candidate diff review; resolve introduced regressions, update audit and domain decisions, report native/platform limits and exact unresolved blockers.

## Preimplementation review resolution

Independent review `/tmp/sprite-candidate-plan-review.md` cleared Tasks1/2 and required refinements now included for3–5. Startup guarantees bounded escalation and fixture reaping, not universal kernel-state completion. SVG admission now defines weighted units and conservatively narrows supported filtered contexts instead of claiming a false exact pixel-pass bound. Native readiness is distinct from stopping and covers every existing follow-up quit path, including zero-cleanup paths. The original forced App::shutdown probe demonstrates baseline irreversible callback bypass; post-fix ordinary native request tests must include the new cancellable callback before final shutdown. No claim of arbitrary forced/Linux compositor termination is made.

Remote synchronization: original candidate investigation baseline a303969; after the user merged PR52 and requested all remote changes, the worktree fast-forwarded to f71efed with all42 candidate file contents preserved. Final integrated verification uses f71efed. Candidate work remains uncommitted and unpublished.

Final result: all task and whole-candidate spec/quality reviews pass. Post-pull f71efed integrated suite874 passed,0 failed,2 ignored; strict workspace/all-target Clippy, formatting, exact GPUI integrity, Python, shell syntax and source policy gates pass. Native macOS qualification and optional missing-shell checks remain explicitly unavailable; no candidate commits or publication. See docs/reviews/sprite-candidate-audit.md for finding mappings and guarantee limits.
