# Give Linux its own `sprite-ui` backend, adapted from GPUI's

Approved for issue #192 on 2026-12-29. Amends ADR 0012. `wgpu` was confirmed the
same day, after it met every limit in the
[PRD](../PRDs/12-29-2026-linux-desktop-backend.md) in
[two measured runs](../performance/linux-gpu-check/README.md).

v0.10.0 replaced GPUI with `sprite-ui`, which had a desktop backend only for
macOS, so Linux lost its window. v0.9.1 still contains the GPUI code that ran
Sprite on Linux every day.

Linux gets a backend inside `sprite-ui`, behind the interfaces macOS uses:

- **Wayland first.** X11 is decided after Wayland works. Phase 1's native X11
  requirement stands until then.
- **Windows, input and fonts are adapted from v0.9.1's GPUI code**, including
  Sprite's own idle-pause and text-commit fixes. Only the needed parts move.
  GPUI does not return as a dependency.
- **`wgpu` draws, on Vulkan.** macOS keeps its Metal renderer.

Consequences: Sprite owns its Wayland code and must fix compositor bugs itself.
Adapted files stay Apache-2.0 and credit Zed Industries, so `sprite-ui` is no
longer wholly `MIT OR Apache-2.0`. Linux and macOS have separate renderers and
shaders, so a new drawing primitive is written twice.

Rejected:

- **`blade`,** which v0.9.1 uses. In the test it needed about 14 MiB less memory
  and drew slightly faster, but `wgpu` checks more of our mistakes, has a much
  larger community and may also serve Windows.
- **`winit`.** Others would maintain the window code, and X11 would be mostly
  included. But Wayland file drop is missing from stable 0.30, and it would
  replace keyboard and input-method behavior already proven with Sprite.
- **Vulkan through `ash`.** The least overhead, but the most unsafe code for one
  maintainer.
- **Fontconfig, FreeType and HarfBuzz directly.** Three C libraries to bind, for
  text that would look less like v0.9.1's. One Fontconfig lookup for `monospace`
  gives the main benefit.
