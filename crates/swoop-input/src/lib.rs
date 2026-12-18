//! # swoop-input
//!
//! * [`EnigoExecutor`]: performs actions with real mouse and keyboard input. The pointer
//!   glides at a configurable speed, so the person can follow what Swoop does.
//! * [`spawn_monitor`]: watches the physical mouse and keyboard so the person always has
//!   priority: moving the mouse pauses Swoop, Esc twice stops it, and a single Esc
//!   declines a pending confirmation.

mod executor;
mod keys;
mod monitor;
#[cfg(all(unix, not(target_os = "macos")))]
pub mod x11;

pub use executor::{EnigoExecutor, InputConfig, DEFAULT_REPEAT_KEY_GAP_MS};
pub use keys::to_enigo_key;
pub use monitor::{spawn_monitor, MonitorConfig, MonitorHandle, MonitorLogic, Signal};

/// A smooth ease-in-out curve for pointer motion.
pub fn ease_in_out(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        2.0 * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(2) / 2.0
    }
}

/// Plan a pointer glide from `from` to `to` at `speed` px/s, sampled at ~120 Hz.
/// Returns the intermediate points (ending exactly at `to`) and the time between them.
pub fn glide_path(
    from: (i32, i32),
    to: (i32, i32),
    speed: f64,
) -> (Vec<(i32, i32)>, std::time::Duration) {
    let dx = (to.0 - from.0) as f64;
    let dy = (to.1 - from.1) as f64;
    let dist = (dx * dx + dy * dy).sqrt();
    if speed <= 0.0 || dist < 3.0 {
        return (vec![to], std::time::Duration::ZERO);
    }
    let duration = (dist / speed).clamp(0.04, 0.8);
    let steps = ((duration * 120.0).ceil() as usize).max(2);
    let points = (1..=steps)
        .map(|i| {
            let e = ease_in_out(i as f64 / steps as f64);
            (
                (from.0 as f64 + dx * e).round() as i32,
                (from.1 as f64 + dy * e).round() as i32,
            )
        })
        .collect();
    (
        points,
        std::time::Duration::from_secs_f64(duration / steps as f64),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glide_ends_on_target_and_respects_speed() {
        let (pts, dt) = glide_path((0, 0), (1000, 0), 2000.0);
        assert_eq!(*pts.last().unwrap(), (1000, 0));
        let total = dt * pts.len() as u32;
        assert!((total.as_secs_f64() - 0.5).abs() < 0.02, "{total:?}");
        assert!(pts.windows(2).all(|w| w[1].0 >= w[0].0), "monotonic");
    }

    #[test]
    fn teleports_when_speed_is_zero_or_distance_tiny() {
        assert_eq!(glide_path((0, 0), (500, 500), 0.0).0, vec![(500, 500)]);
        assert_eq!(glide_path((10, 10), (11, 11), 3000.0).0, vec![(11, 11)]);
    }

    #[test]
    fn easing_is_bounded() {
        assert_eq!(ease_in_out(0.0), 0.0);
        assert_eq!(ease_in_out(1.0), 1.0);
        assert!((ease_in_out(0.5) - 0.5).abs() < 1e-9);
    }
}
