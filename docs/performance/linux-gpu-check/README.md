# Linux GPU library check

Step 0 of [the Linux backend PRD](../../PRDs/12-29-2026-linux-desktop-backend.md),
issue #192. `wgpu` 31.0.1 is compared with the `blade-graphics` 0.7.1 that
Sprite v0.9.1 uses, drawing the same grid on Intel(R) UHD Graphics (TGL GT1)
at 1882x1136 pixels.

| Measure | Limit | First run | Second run |
| --- | ---: | ---: | ---: |
| idle CPU ticks above blade | 0 | 0 | 0 |
| idle frames drawn | 0 | 0 | 0 |
| added memory, % of v0.9.1 | 20 | 16.372 | 15.818 |
| added GPU memory, KiB | 0 | -2052 | -2052 |
| draw time above blade, % | 10 | 6.057 | 3.937 |
| added program size, MB | 10 | 2.256 | 2.256 |

Memory is what `wgpu` adds over `blade`, as a share of an idle v0.9.1. The test
program has no real fonts, images or partial grid uploads, so the PRD's limits
are checked again on the complete application.

## Reading the numbers

- Both test programs were built with Arch's Rust 1.100.1, not the 1.98.1 Sprite
  pins: `rustup run` found the system `cargo` first. They used the same compiler,
  so the comparison is fair. Lints and tests were repeated on 1.98.1 and pass;
  the measurements were not.
- Another window shared the workspace, so every test window was 1882x1136
  pixels, about a quarter of the 3840x2400 screen. All programs had the same
  size, so the comparison is fair, but a full-screen window was not measured.
- Added memory is about 14 MiB, the closest result to its limit.
- Frame times vary: single `wgpu` runs had medians from 0.84 to 0.97 ms, against
  0.83 to 0.87 ms for `blade`. The percentages above are therefore approximate.
  Times cover drawing one frame and waiting for the GPU to finish it.
- Idle CPU is counted in 10 ms steps over 15 seconds. Zero means less than one
  step, not no work at all.

The program is on the branch `probe/192-gpu-check`, in `probes/linux-gpu-check`.
