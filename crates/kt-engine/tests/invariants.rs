//! Permanent self-contained CI invariant suite locking down every KFX firmware contract,
//! hostile/fuzz security defense, rejection guard, and on-device Kindle lifecycle invariant.
//!
//! Runs unconditionally on `cargo test --locked` with zero external fixture dependencies.

mod invariants {
    pub mod device_lifecycle;
    pub mod hostile_security;
    pub mod kfx_firmware_contracts;
    pub mod kfx_spec;
    pub mod pdf_and_exif;
}
