//! The code that Slint makes from `ui/ui/*.slint`.
//!
//! It is half of the app, and only sets up windows and layouts. In a crate of its own it can be built
//! to be small, while search, previews and archives stay built for speed.
slint::include_modules!();
