# eframe 0.37.0, patched for SaveVault

This is eframe 0.37.0 from crates.io (MIT OR Apache-2.0, https://github.com/emilk/egui) with one
change, used through `[patch.crates-io]` in the top `Cargo.toml`.

## The change

`src/native/glow_integration.rs`, where the main window's frame is presented: a failed
`swap_buffers` used to end the app (`gl_surface.swap_buffers(context)?`). It now logs a warning,
asks for another frame and carries on, the way eframe already treats a failed swap of any other
viewport. After 120 failures in a row (about two seconds) the error is returned as before.

## Why

On NVIDIA's driver under Wayland, growing the window quickly (maximizing, dragging an edge) can
make the driver briefly fail to allocate a buffer (`Failed to allocate NVKMS memory for GEM
object` in the kernel log). EGL reports `EGL_BAD_ALLOC` (3003) for that frame and recovers on
the next one, but eframe closed the window: SaveVault logged
`The window stopped with an error: glutin error: [3003] out of memory` (2026-12-18).

## Updating eframe

Take the new version from crates.io, apply the same change (search for `SaveVault patch`), or
drop this copy and the `[patch.crates-io]` entry once upstream handles it.
