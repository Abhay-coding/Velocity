# Changed dependencies

Velocity draws with FemtoVG on the graphics card. These two copies from crates.io make text and icons sharper. They keep their own licenses.

- `i-slint-renderer-femtovg` 1.18.1, `itemrenderer.rs`: rounded boxes that clip their contents, such as the results list and the sidebar, are drawn to a texture first. The texture now lands on whole screen pixels. At 125% scaling it could land between pixels, which blurred everything inside.
- `femtovg` 0.27.0, `src/text.rs`: raises the contrast of letter edges a little. The book, tests and changelog are left out.

Search for `Velocity:` and `pixel_aligned` to find the changes. The root `Cargo.toml` points Cargo here. When Slint is upgraded, copy the matching versions and make the same changes, or remove this folder and the `[patch.crates-io]` entries to go back to the standard drawing.
