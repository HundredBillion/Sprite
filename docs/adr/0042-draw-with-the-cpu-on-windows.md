# Draw with the CPU on Windows

Approved for issue #193 on 2026-12-31. Extends ADR 0041, which expected that
`wgpu` "may also serve Windows".

Windows needs a `sprite-ui` backend. The machine Sprite is slowest on is a cloud
server without a graphics card, where Direct3D itself runs on the CPU (WARP).
Measured there at 3024×1964 with 177×61 cells full of text:

| | `wgpu` on Direct3D 12 | `SoftwareGpu` |
| --- | --- | --- |
| Every row changes | about 76 ms | about 7 ms |
| One row changes | about 76 ms, or 3 ms if it drew only that row | 0.4 ms |
| Nothing changes | not measured | 0.02 ms |

Copying the image to the window is not included. It took about 3 ms for all of
it and 0.03 ms for one row. The two benchmarks used different letter shapes.

Windows gets a renderer that draws with the CPU, `SoftwareGpu`. It keeps the
finished image, compares a digest of every 64×32 tile with the last frame's, and
draws only tiles that changed. Large changes use up to four threads.

Consequences: a new drawing primitive is written three times, for Metal, `wgpu`
and the CPU. To keep them alike, `wgpu` and the CPU run the same pixel tests, and
a Linux test compares one picture from both. Large animated effects cost more
than on a GPU.

Rejected for now: **`wgpu` on Direct3D 12.** It works on Windows with few changes
and would suit machines with a graphics card, but it is the slower choice on
machines without one, and its tests crash there when run in parallel. It can be
added beside `SoftwareGpu` once that is understood.
