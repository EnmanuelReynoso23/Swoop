//! # swoop-a11y
//!
//! What is on screen as named elements with exact boxes, read from the
//! accessibility tree: AT-SPI on Linux. Elsewhere [`connect`] fails and Swoop
//! works from pixels alone.
//!
//! A snapshot asks the active window for its visible, interactive elements in one
//! D-Bus call (`Collection.GetMatches`), then reads every element's name, role,
//! states and box concurrently. Nothing is stored: the list lives with the frame it
//! was read for.

use std::sync::Arc;

use swoop_core::Accessibility;

#[cfg(all(unix, not(target_os = "macos")))]
mod linux;

/// Connect to the accessibility bus. With `enable`, ask apps to expose their
/// elements (what a screen reader does; Chromium and Firefox only do it then).
pub async fn connect(enable: bool) -> Result<Arc<dyn Accessibility>, String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let a = linux::AtSpi::connect(enable).await?;
        Ok(Arc::new(a))
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        let _ = enable;
        Err("reading on-screen elements is only available on Linux for now".into())
    }
}
