# Admit supported SVG filter work

Small final SVG rasters can still require costly synchronous filters. At the shared element/list decoder, retain filter-free behavior and admit ordinary supported group filters only when their defined weighted accounting fits 1,048,576 units. Charge the maximum of the clipped source-layer raster area and the unclipped transformed filter-region area for each primitive use, preserve reused-filter multiplicity, and cap accounting traversal, depth, primitive and merge-input counts before raster rendering. Refused images use existing cached absent-image behavior.

This is a deterministic admission model, not literal renderer operations or a latency deadline. Initially refuse variable-work primitives and filtered special rendering contexts whose true transforms/source rasters require different accounting; modest supported icons remain compatible. Parser, text/path work, aggregate frame cost and all process allocations remain outside this invariant. An asynchronous renderer would preserve more filter compatibility and remove foreground decoding, but requires pending-cache generations, job admission and completion ownership while still permitting expensive worker jobs. The supported-filter boundary is the smaller effective correction for the demonstrated repeated-filter defect; ADR0022's final raster/cache bounds remain in force.

## Enforced model

The private `surface/render/svg_filters.rs` admission helper runs after usvg
parsing and final-output checks, before the first output Pixmap allocation.
A tree with no filters bypasses this policy. For a filtered document, ordinary
rendered group uses are charged separately, even when they share a definition.
Text follows its flattened ordinary group; pattern paints, masks, clip subroots
and embedded SVG images are scanned structurally and refused if they contain a
filter. `feImage` and all other unsupported primitives are refused.

For each admitted primitive use, charge
`max(clipped source-layer integer area, unclipped transformed filter-region integer area) * weight`.
The source layer follows pinned resvg 0.45.1 integer bbox expansion for unfiltered
isolated ancestors, clipping to `(-2w, -2h, 5w, 5h)` and translation by the clipped
layer origin before children. Filtered layers do not receive the antialias
expansion. A completely clipped ordinary layer has no rendered descendants or
primitive uses to charge; its own filter-region dimensions are still checked.
Different filter regions on one group share its actual union source area.

| Primitive | Admission weight |
| --- | ---: |
| Blend, color matrix, component transfer, composite | 4 |
| Flood | 2 |
| Offset | 3 |
| Gaussian blur | 12 |
| Drop shadow | 20 |
| Merge | 2 + 2 × input count |

Refuse above 1,048,576 units per decode, 4096 node/use visits, depth 64,
64 primitive uses or 128 merge inputs. All arithmetic is checked and refusal
short-circuits immediately. Refuse nonfinite or unrepresentable transformed
rectangles and filter-region dimensions above 4096, before intermediate raster
allocation. Morphology, convolution, turbulence, lighting, displacement, tile
and image primitives remain unsupported. These conservative weights cover a
chosen policy for known full-image/copy/color/blur/composition work; they are not
an estimate of exact machine instructions or renderer pixel traversals.

The compatibility restriction applies to previously accepted filtered SVGs.
Modest ordinary blur, shadow, flood, merge and color icons continue rendering at
their actual display scale; a 32-flood control fits at 64px but exceeds the model
at 128px, including a legal 64px list icon at scale factor 2. Refusal occupies the
existing negative cache slot in both element and list consumers; redraws do not
repeat decoding. Cache reset and output raster budgets retain their previous
semantics. Parsing, system-font loading, text shaping, path complexity, unfiltered
pattern repetition, aggregate per-frame work, native texture copies and every
intermediate/process allocation are outside the invariant. This policy makes no
foreground wall-clock latency guarantee.

Implementation evidence uses resvg/usvg 0.45.1 resolved in Cargo.lock and
sprite-app's declared 0.45.1 dependency, specifically resvg `render.rs`, `lib.rs`
and `filter/mod.rs`, usvg `Group::should_isolate`, `layer_bounding_box`,
`Node::subroots`, filter kinds and merge inputs, and tiny-skia-path 0.11.4's
integer-rectangle conversion. Deterministic regressions exercise the actual
decoder, element render cache and list image-cache consumer, plus exact weighted
accounting for unequal regions, reused definitions and isolated ancestors.

## Primitive region conversion qualification

The same finite, representable integer and 4096-dimension checks also apply to
**each primitive subregion** in the actual shifted filter transform, independently
of the enclosing filter rectangle. resvg converts that metadata before dispatching
any primitive; tiny-skia's conversion unwraps an integer rectangle constructor.
Admission also checks the negated filter origin and the relative primitive
rectangle coordinates and endpoints used for result clipping, using checked
arithmetic instead of tiny-skia's unchecked translation addition. A primitive
subregion need not allocate its own dimensions to require safe conversion.

This qualification preserves the weighted-area formula above: primitive metadata
is validated but does not add a new charged area. It deliberately refuses
previously accepted overlarge primitive regions, even when the enclosing filter
and output stay small. The clipping check is conservatively applied to all
supported primitives, including offset metadata for which resvg disables normal
subregion clipping. Bounded decoder/cache tests cover overlarge metadata with a
16px output; pure rectangle tests cover integer representability and relative
translation without raster allocation. This guard does not claim that every
possible renderer numeric calculation or failure mode has been bounded.
