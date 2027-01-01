# Linux desktop comparison with v0.9.1

Step 5 of [the Linux backend PRD](../../PRDs/12-29-2026-linux-desktop-backend.md),
issue #192, checks the complete application against v0.9.1. Measured on
2026-12-31 in full screen at 3840x2400 and scale 2, on Intel UHD Graphics
(TGL GT1), in a hidden `sway` session.

| Measure | v0.9.1 | New | Limit |
| --- | ---: | ---: | --- |
| Idle CPU, 10 ms ticks in 10 s | 0 | 0 | no higher |
| Resident memory at rest, MB | 134 | 145 (+8%) | +20% |
| GPU memory, MB | 403 | 181 | no higher |
| GPU time for a busy frame, ms | 18.6, 18.4 | 11.9, 15.3 | +10% |
| Program size, MB | 25.5 | 21.0 | +10 MB |

Every limit is met.

## Reading the numbers

- A busy frame changes every letter and color. Its time is the median of the
  Intel driver's own timer, `INTEL_MEASURE=draw`, in two rounds. The timer makes
  the GPU finish each draw before the next, so real frames may overlap more.
- Before the last change a busy frame took 21.3 to 21.5 ms, about 15% more than
  v0.9.1. Four plain backgrounds took 16 ms of it, because every pixel loaded
  its rectangle's whole description. They now take 7 ms.
- `drm-engine-render` was tried first. It varied too much to judge a 10% limit.
- Other programs were compiling during some runs. The second value for the new
  build and all timings of large output are therefore uncertain. Printing
  3 million lines was as fast as v0.9.1 or faster in most runs.
- Memory after printing 3 million lines was 150 MB, against 177 MB.
- Another window or a real display was not part of this comparison.
